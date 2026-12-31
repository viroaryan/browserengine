//! HTML5 Constraint Validation, FormData/Multipart Serialization, Control State Machines,
//! Custom Elements v1 Upgrade/Reaction Queue, and `<slot>` Slotting Engine.
//!
//! Implements Phase 6/10 Part B for `nirvana_html`:
//! - **HTML5 Constraint Validation Engine** (`FormValidator`, `ValidityState`, `ValidationMessage`,
//!   `InputConstraintSpec`, `UserInteractedTracker`):
//!   - `valueMissing`, `typeMismatch` (WHATWG email/URL validation), `patternMismatch`
//!     (ECMAScript `RegExp` `u`-anchored matcher), `tooLong`/`tooShort` (UTF-16 code-unit
//!     counting), `rangeUnderflow`/`rangeOverflow`, `stepMismatch` (IEEE-safe exact decimal
//!     arithmetic for integers, floats, dates, and times), `customError`, `willValidate`
//!     (disabled/readonly/hidden/datalist/fieldset-legend exclusion), `:valid`/`:invalid`/
//!     `:user-valid`/`:user-invalid`/`:in-range`/`:out-of-range` pseudo-states, and
//!     `stepUp(n)`/`stepDown(n)`.
//! - **HTML5 Form Submission, FormData & `ElementInternals`** (`FormDataSet`, `FormEntry`,
//!   `FormEncoding::{UrlEncoded, MultipartFormData, TextPlain}`, `ElementInternals`, `FormSubmitter`):
//!   - WHATWG constructing-the-entry-list (disabled exclusion, `<fieldset disabled>` excluding
//!     first `<legend>` child, checked radio/checkbox, `<select>` options, image coordinates,
//!     submitter button `name`/`value`, `dirname`, `_charset_`, and `ElementInternals` values),
//!     RFC 7578 `multipart/form-data` boundary generation, encoding, and lossless roundtrip parsing,
//!     and `FormData` JS-compatible API (`append`/`delete`/`get`/`getAll`/`has`/`set`).
//! - **Input Control & Picker State Machines** (`DateTimeColorParser`, `RadioGroupCoordinator`,
//!   `DatalistFilter`, `FileInputState`, `SelectControlState`):
//!   - Parsing, normalizing, comparing, and stepping `date`, `month`, `week`, `time`,
//!     `datetime-local`, `number`, `range`, and `color` (`#rrggbb`), radio group mutual
//!     exclusion and required-group semantics, `<datalist>` prefix/substring matching, and
//!     multi-file `accept` MIME/extension filtering.
//! - **Custom Elements v1 & `<slot>` Slotting Engine** (`CustomElementRegistry`, `ReactionQueue`,
//!   `CustomElementReaction`, `SlotAssignmentEngine`, `ShadowSlotMode`):
//!   - WHATWG §4.13.2 `PotentialCustomElementName` validation, `[CEReactions]` backup element
//!     queue stacks, ordered `connectedCallback`/`disconnectedCallback`/`adoptedCallback`/
//!     `attributeChangedCallback`/`formAssociatedCallback`, tree-order upgrades, and Named +
//!     Manual `HTMLSlotElement.assign()` slotting (`assignedNodes({flatten})`, `assignedElements`,
//!     nested slot forwarding, and coalesced `slotchange` events).

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

use nirvana_dom::{DomTree, Namespace, NodeData, NodeId, NodeType};

// ============================================================================
// Section 1: Control Classification, UTF-16 & Sanitization, and ValidityState
// ============================================================================

/// All 22 HTML `<input type="...">` states defined by WHATWG HTML §4.10.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum InputType {
    Hidden,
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
}

impl InputType {
    /// Parses an HTML `type` attribute value ASCII-case-insensitively with WHATWG fallback to `Text`.
    pub fn from_attr(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::Text;
        };
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "hidden" => Self::Hidden,
            "text" => Self::Text,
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
            _ => Self::Text,
        }
    }

    /// Returns the canonical lowercase HTML attribute keyword for this input type.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hidden => "hidden",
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
        }
    }

    /// Returns `true` if this input type is barred from constraint validation per WHATWG HTML §4.10.5.
    pub fn is_barred_from_validation(self) -> bool {
        matches!(self, Self::Hidden | Self::Reset | Self::Button)
    }

    /// Returns `true` if this input type is a button (`submit`, `image`, `reset`, `button`).
    pub fn is_button(self) -> bool {
        matches!(self, Self::Submit | Self::Image | Self::Reset | Self::Button)
    }

    /// Returns `true` if this input type is a submit button (`submit` or `image`).
    pub fn is_submit_button(self) -> bool {
        matches!(self, Self::Submit | Self::Image)
    }

    /// Returns `true` if the `required` attribute applies to this input type.
    pub fn supports_required(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Search
                | Self::Url
                | Self::Tel
                | Self::Email
                | Self::Password
                | Self::Date
                | Self::Month
                | Self::Week
                | Self::Time
                | Self::DatetimeLocal
                | Self::Number
                | Self::Checkbox
                | Self::Radio
                | Self::File
        )
    }

    /// Returns `true` if the `pattern` attribute applies to this input type.
    pub fn supports_pattern(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Search | Self::Url | Self::Tel | Self::Email | Self::Password
        )
    }

    /// Returns `true` if `minlength` and `maxlength` apply to this input type.
    pub fn supports_length_constraints(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Search | Self::Url | Self::Tel | Self::Email | Self::Password
        )
    }

    /// Returns `true` if `min` and `max` apply to this input type.
    pub fn supports_min_max(self) -> bool {
        matches!(
            self,
            Self::Date
                | Self::Month
                | Self::Week
                | Self::Time
                | Self::DatetimeLocal
                | Self::Number
                | Self::Range
        )
    }

    /// Returns `true` if the `step` attribute and `stepUp`/`stepDown` apply to this input type.
    pub fn supports_step(self) -> bool {
        self.supports_min_max()
    }

    /// Returns `true` if `readonly` applies to this input type.
    pub fn supports_readonly(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Search
                | Self::Url
                | Self::Tel
                | Self::Email
                | Self::Password
                | Self::Date
                | Self::Month
                | Self::Week
                | Self::Time
                | Self::DatetimeLocal
                | Self::Number
        )
    }

    /// Returns `true` if `multiple` applies to this input type (`email` or `file`).
    pub fn supports_multiple(self) -> bool {
        matches!(self, Self::Email | Self::File)
    }

    /// Returns `true` if `placeholder` applies to this input type.
    pub fn supports_placeholder(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Search | Self::Url | Self::Tel | Self::Email | Self::Password | Self::Number
        )
    }

    /// Returns `true` if `:in-range` and `:out-of-range` can match this input type.
    pub fn is_range_capable(self) -> bool {
        self.supports_min_max()
    }

    /// Returns `true` if the input type is single-line text-like (strips `\r` and `\n`).
    pub fn strips_line_breaks(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Search | Self::Url | Self::Tel | Self::Email | Self::Password
        )
    }

    /// Returns the WHATWG default step value for step-capable types (in spec units before scale).
    pub fn default_step(self) -> Option<&'static str> {
        match self {
            Self::Date
            | Self::Month
            | Self::Week
            | Self::Number
            | Self::Range => Some("1"),
            Self::Time | Self::DatetimeLocal => Some("60"),
            _ => None,
        }
    }

    /// Returns the WHATWG step scale factor converting `step` attribute values to internal units.
    ///
    /// - `date`: `86_400_000` ms/day (or 1 day in day-units)
    /// - `month`: `1` month
    /// - `week`: `604_800_000` ms/week (or 1 week in week-units)
    /// - `time`, `datetime-local`: `1_000` ms/second
    /// - `number`, `range`: `1`
    pub fn step_scale_factor_ms(self) -> i64 {
        match self {
            Self::Date => 86_400_000,
            Self::Month => 1,
            Self::Week => 604_800_000,
            Self::Time | Self::DatetimeLocal => 1_000,
            _ => 1,
        }
    }
}

/// Classification of any HTML form-associated or form-listed control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControlKind {
    Input(InputType),
    Select,
    Textarea,
    Button(ButtonType),
    Output,
    Fieldset,
    Object,
    FormAssociatedCustom,
}

/// HTML `<button type="...">` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ButtonType {
    #[default]
    Submit,
    Reset,
    Button,
}

impl ButtonType {
    /// Parses `<button type>` with WHATWG default `"submit"`.
    pub fn from_attr(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::Submit;
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "reset" => Self::Reset,
            "button" => Self::Button,
            _ => Self::Submit,
        }
    }
}

impl ControlKind {
    /// Identifies the control kind from a DOM element's tag name, `type` attribute, and custom status.
    pub fn from_element(
        tag_name: &str,
        type_attr: Option<&str>,
        is_form_associated_custom: bool,
    ) -> Option<Self> {
        if is_form_associated_custom {
            return Some(Self::FormAssociatedCustom);
        }
        match tag_name.to_ascii_lowercase().as_str() {
            "input" => Some(Self::Input(InputType::from_attr(type_attr))),
            "select" => Some(Self::Select),
            "textarea" => Some(Self::Textarea),
            "button" => Some(Self::Button(ButtonType::from_attr(type_attr))),
            "output" => Some(Self::Output),
            "fieldset" => Some(Self::Fieldset),
            "object" => Some(Self::Object),
            _ => None,
        }
    }

    /// Returns `true` if this control is a listed element of a `<form>` per WHATWG HTML §4.10.2.
    pub fn is_listed(self) -> bool {
        true
    }

    /// Returns `true` if this control is submittable (`input`, `select`, `textarea`, `button`, `object`, custom).
    pub fn is_submittable(self) -> bool {
        !matches!(self, Self::Output | Self::Fieldset)
    }

    /// Returns `true` if this control participates in constraint validation.
    pub fn is_candidate_for_validation_type(self) -> bool {
        match self {
            Self::Input(it) => !it.is_barred_from_validation(),
            Self::Select | Self::Textarea | Self::FormAssociatedCustom => true,
            Self::Button(ButtonType::Submit) => true,
            Self::Button(_) | Self::Output | Self::Fieldset | Self::Object => false,
        }
    }
}

/// Counts UTF-16 code units in `s` as specified by HTML `minlength`/`maxlength` and JS `String.length`.
#[inline]
pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Truncates `s` to at most `max_units` UTF-16 code units without splitting any UTF-8 scalar value.
pub fn utf16_truncate(s: &str, max_units: usize) -> String {
    let mut used = 0usize;
    let mut end_byte = 0usize;
    for (idx, ch) in s.char_indices() {
        let ch_units = ch.len_utf16();
        if used + ch_units > max_units {
            break;
        }
        used += ch_units;
        end_byte = idx + ch.len_utf8();
    }
    s[..end_byte].to_string()
}

/// Strips ASCII line breaks (`\r` and `\n`) for single-line HTML `<input>` value sanitization.
pub fn strip_line_breaks(s: &str) -> String {
    if !s.bytes().any(|b| b == b'\r' || b == b'\n') {
        return s.to_string();
    }
    s.chars().filter(|&c| c != '\r' && c != '\n').collect()
}

/// Normalizes line endings in `s` to `\n` (used for `<textarea>` API value and length checks).
pub fn normalize_newlines_lf(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// Normalizes line endings in `s` to CRLF (`\r\n`) as required for WHATWG form entry lists.
pub fn normalize_newlines_crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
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

/// Strips leading and trailing ASCII whitespace per WHATWG Infra.
#[inline]
pub fn strip_leading_trailing_ascii_whitespace(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '))
}

/// Sanitizes an `<input>` value according to its `InputType` per WHATWG HTML §4.10.5.1 value sanitization.
pub fn sanitize_input_value(input_type: InputType, raw: &str) -> String {
    match input_type {
        InputType::Text | InputType::Search | InputType::Tel | InputType::Password => {
            strip_line_breaks(raw)
        }
        InputType::Url => {
            let no_breaks = strip_line_breaks(raw);
            strip_leading_trailing_ascii_whitespace(&no_breaks).to_string()
        }
        InputType::Email => {
            let no_breaks = strip_line_breaks(raw);
            strip_leading_trailing_ascii_whitespace(&no_breaks).to_string()
        }
        InputType::Number => {
            let trimmed = strip_leading_trailing_ascii_whitespace(raw);
            if parse_html_float(trimmed).is_some() {
                trimmed.to_string()
            } else {
                String::new()
            }
        }
        InputType::Color => {
            if let Some(c) = DateTimeColorParser::parse_simple_color(raw) {
                c.to_hex_string()
            } else {
                "#000000".to_string()
            }
        }
        InputType::Date => {
            if DateTimeColorParser::parse_date(raw).is_some() {
                raw.to_string()
            } else {
                String::new()
            }
        }
        InputType::Month => {
            if DateTimeColorParser::parse_month(raw).is_some() {
                raw.to_string()
            } else {
                String::new()
            }
        }
        InputType::Week => {
            if DateTimeColorParser::parse_week(raw).is_some() {
                raw.to_string()
            } else {
                String::new()
            }
        }
        InputType::Time => {
            if let Some(t) = DateTimeColorParser::parse_time(raw) {
                t.to_canonical_string()
            } else {
                String::new()
            }
        }
        InputType::DatetimeLocal => {
            if let Some(dt) = DateTimeColorParser::parse_datetime_local(raw) {
                dt.to_canonical_string()
            } else {
                String::new()
            }
        }
        _ => raw.to_string(),
    }
}

/// The value an `<input>` shows to script and submits: the stored `raw` value run through
/// its type's value sanitization, with a range clamped to `min`/`max` and aligned to `step`.
pub fn sanitized_input_value(tree: &DomTree, input: NodeId, raw: &str) -> String {
    let ty = InputType::from_attr(tree.get_attribute(input, "type"));
    if ty == InputType::Range {
        return DateTimeColorParser::sanitize_range_value(
            raw,
            tree.get_attribute(input, "min"),
            tree.get_attribute(input, "max"),
            tree.get_attribute(input, "step"),
        );
    }
    sanitize_input_value(ty, raw)
}

/// Milliseconds from 1970-01-01 UTC to the Monday of `1970-W01` (1969-12-29): the offset
/// between `week` values' internal step units and `valueAsNumber`.
const WEEK_EPOCH_OFFSET_MS: i64 = 259_200_000;

/// `valueAsNumber` of an `<input>` (WHATWG HTML §4.10.5.4): ms for `date`, `week`, `time` and
/// `datetime-local`, months for `month`, the number for `number` and `range`. `None` (NaN)
/// for an empty or invalid value or another type.
pub fn input_value_as_number(ty: InputType, value: &str) -> Option<f64> {
    let d = DateTimeColorParser::value_to_decimal(ty, value)?.to_f64();
    Some(if ty == InputType::Week { d - WEEK_EPOCH_OFFSET_MS as f64 } else { d })
}

/// The value string for setting `valueAsNumber` to `n` on an input of type `ty`; `None`
/// when `n` is not finite. Fractions of a day, month or minute are dropped as the type
/// requires.
pub fn input_value_from_number(ty: InputType, n: f64) -> Option<String> {
    if !n.is_finite() {
        return None;
    }
    let internal = if ty == InputType::Week { n + WEEK_EPOCH_OFFSET_MS as f64 } else { n };
    let d = match ty {
        InputType::Number | InputType::Range => ExactDecimal::parse_html(&format!("{internal}")).ok()?,
        _ => ExactDecimal::from_i128(internal.floor() as i128),
    };
    DateTimeColorParser::decimal_to_value(ty, d)
}

/// Whether `valueAsNumber` applies to an input type (others throw InvalidStateError on set).
pub fn input_type_has_value_as_number(ty: InputType) -> bool {
    matches!(
        ty,
        InputType::Date
            | InputType::Month
            | InputType::Week
            | InputType::Time
            | InputType::DatetimeLocal
            | InputType::Number
            | InputType::Range
    )
}

/// `stepUp(n)` (negative `n` steps down) on an input in `tree`, using its `min`, `max`,
/// `step` and default value: the new value, or the error that `stepUp` throws.
pub fn step_input_value(tree: &DomTree, input: NodeId, current: &str, n: i64) -> Result<String, StepError> {
    let mut spec = InputConstraintSpec::from_dom(tree, input)
        .ok_or_else(|| StepError::InvalidStateError("element is not an <input> control".into()))?;
    spec.value = current.to_string();
    spec.step_up(n)
}

/// Parses a WHATWG HTML floating-point number string (`-?[0-9]+(\.[0-9]+)?([eE][+-]?[0-9]+)?`),
/// rejecting `NaN`, `Infinity`, leading `+`? Wait: WHATWG §2.4.4.3 rejects leading `+` and whitespace-padded
/// strings unless trimmed prior to call, and requires finite `f64`.
pub fn parse_html_float(raw: &str) -> Option<f64> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    if bytes[i] == b'-' {
        i += 1;
    }
    let mut has_digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digits = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let mut frac_digits = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            frac_digits += 1;
            has_digits = true;
            i += 1;
        }
        if frac_digits == 0 {
            return None;
        }
    }
    if !has_digits {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut exp_digits = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            exp_digits += 1;
            i += 1;
        }
        if exp_digits == 0 {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let parsed: f64 = raw.parse().ok()?;
    if parsed.is_finite() {
        Some(parsed)
    } else {
        None
    }
}

/// Enumeration of individual constraint validity flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValidityFlag {
    ValueMissing,
    TypeMismatch,
    PatternMismatch,
    TooLong,
    TooShort,
    RangeUnderflow,
    RangeOverflow,
    StepMismatch,
    BadInput,
    CustomError,
}

impl ValidityFlag {
    /// Returns the DOM `ValidityState` property name in camelCase.
    pub fn as_dom_property(self) -> &'static str {
        match self {
            Self::ValueMissing => "valueMissing",
            Self::TypeMismatch => "typeMismatch",
            Self::PatternMismatch => "patternMismatch",
            Self::TooLong => "tooLong",
            Self::TooShort => "tooShort",
            Self::RangeUnderflow => "rangeUnderflow",
            Self::RangeOverflow => "rangeOverflow",
            Self::StepMismatch => "stepMismatch",
            Self::BadInput => "badInput",
            Self::CustomError => "customError",
        }
    }
}

/// Complete HTML5 `ValidityState` (§4.10.19.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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
    /// Creates an all-false (`valid == true`) `ValidityState`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if all constraint error flags are `false` (`ValidityState.valid`).
    #[inline]
    pub fn valid(&self) -> bool {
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

    /// Returns `true` if at least one constraint error flag is `true`.
    #[inline]
    pub fn has_error(&self) -> bool {
        !self.valid()
    }

    /// Returns all active `ValidityFlag` values in WHATWG priority order.
    pub fn active_flags(&self) -> Vec<ValidityFlag> {
        let mut out = Vec::new();
        if self.custom_error {
            out.push(ValidityFlag::CustomError);
        }
        if self.value_missing {
            out.push(ValidityFlag::ValueMissing);
        }
        if self.type_mismatch {
            out.push(ValidityFlag::TypeMismatch);
        }
        if self.bad_input {
            out.push(ValidityFlag::BadInput);
        }
        if self.pattern_mismatch {
            out.push(ValidityFlag::PatternMismatch);
        }
        if self.too_long {
            out.push(ValidityFlag::TooLong);
        }
        if self.too_short {
            out.push(ValidityFlag::TooShort);
        }
        if self.range_underflow {
            out.push(ValidityFlag::RangeUnderflow);
        }
        if self.range_overflow {
            out.push(ValidityFlag::RangeOverflow);
        }
        if self.step_mismatch {
            out.push(ValidityFlag::StepMismatch);
        }
        out
    }

    /// Returns the highest-priority failing flag, if any.
    pub fn primary_flag(&self) -> Option<ValidityFlag> {
        self.active_flags().into_iter().next()
    }

    /// Merges another `ValidityState` into `self` via logical OR.
    pub fn merge(&mut self, other: &Self) {
        self.value_missing |= other.value_missing;
        self.type_mismatch |= other.type_mismatch;
        self.pattern_mismatch |= other.pattern_mismatch;
        self.too_long |= other.too_long;
        self.too_short |= other.too_short;
        self.range_underflow |= other.range_underflow;
        self.range_overflow |= other.range_overflow;
        self.step_mismatch |= other.step_mismatch;
        self.bad_input |= other.bad_input;
        self.custom_error |= other.custom_error;
    }

    /// Converts to `nirvana_dom::ValidityStateFlags`.
    pub fn to_dom_flags(&self) -> nirvana_dom::ValidityStateFlags {
        nirvana_dom::ValidityStateFlags {
            value_missing: self.value_missing,
            type_mismatch: self.type_mismatch,
            pattern_mismatch: self.pattern_mismatch,
            too_long: self.too_long,
            too_short: self.too_short,
            range_underflow: self.range_underflow,
            range_overflow: self.range_overflow,
            step_mismatch: self.step_mismatch,
            bad_input: self.bad_input,
            custom_error: self.custom_error,
        }
    }
}

impl From<nirvana_dom::ValidityStateFlags> for ValidityState {
    fn from(f: nirvana_dom::ValidityStateFlags) -> Self {
        Self {
            value_missing: f.value_missing,
            type_mismatch: f.type_mismatch,
            pattern_mismatch: f.pattern_mismatch,
            too_long: f.too_long,
            too_short: f.too_short,
            range_underflow: f.range_underflow,
            range_overflow: f.range_overflow,
            step_mismatch: f.step_mismatch,
            bad_input: f.bad_input,
            custom_error: f.custom_error,
        }
    }
}

/// Locale templates for human-readable `validationMessage` strings.
#[derive(Debug, Clone)]
pub struct ValidationLocale {
    pub value_missing_text: String,
    pub value_missing_checkbox: String,
    pub value_missing_radio: String,
    pub value_missing_select: String,
    pub value_missing_file: String,
    pub type_mismatch_email: String,
    pub type_mismatch_url: String,
    pub pattern_mismatch: String,
    pub bad_input: String,
}

impl Default for ValidationLocale {
    fn default() -> Self {
        Self {
            value_missing_text: "Please fill out this field.".to_string(),
            value_missing_checkbox: "Please check this box if you want to proceed.".to_string(),
            value_missing_radio: "Please select one of these options.".to_string(),
            value_missing_select: "Please select an item in the list.".to_string(),
            value_missing_file: "Please select a file.".to_string(),
            type_mismatch_email: "Please enter an email address.".to_string(),
            type_mismatch_url: "Please enter a URL.".to_string(),
            pattern_mismatch: "Please match the requested format.".to_string(),
            bad_input: "Please enter a valid value.".to_string(),
        }
    }
}

/// Structured contextual data used by `ValidationMessage` to generate spec-compliant `validationMessage`.
#[derive(Debug, Clone, Default)]
pub struct ValidationMessageContext {
    pub control_kind: Option<ControlKind>,
    pub custom_message: String,
    pub current_utf16_len: usize,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub min_bound: Option<String>,
    pub max_bound: Option<String>,
    pub nearest_steps: Option<(String, String)>,
    pub title_hint: Option<String>,
}

/// Generates HTML5 `validationMessage` text from a `ValidityState` and context.
#[derive(Debug, Clone, Default)]
pub struct ValidationMessage {
    pub locale: ValidationLocale,
}

impl ValidationMessage {
    /// Creates a formatter with the default English locale.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a formatter with custom localized templates.
    pub fn with_locale(locale: ValidationLocale) -> Self {
        Self { locale }
    }

    /// Formats the `validationMessage` for `validity` given `ctx`. Returns `""` when valid.
    pub fn format(&self, validity: &ValidityState, ctx: &ValidationMessageContext) -> String {
        let Some(flag) = validity.primary_flag() else {
            return String::new();
        };
        match flag {
            ValidityFlag::CustomError => ctx.custom_message.clone(),
            ValidityFlag::ValueMissing => match ctx.control_kind {
                Some(ControlKind::Input(InputType::Checkbox)) => {
                    self.locale.value_missing_checkbox.clone()
                }
                Some(ControlKind::Input(InputType::Radio)) => {
                    self.locale.value_missing_radio.clone()
                }
                Some(ControlKind::Input(InputType::File)) => {
                    self.locale.value_missing_file.clone()
                }
                Some(ControlKind::Select) => self.locale.value_missing_select.clone(),
                _ => self.locale.value_missing_text.clone(),
            },
            ValidityFlag::TypeMismatch => match ctx.control_kind {
                Some(ControlKind::Input(InputType::Email)) => {
                    self.locale.type_mismatch_email.clone()
                }
                Some(ControlKind::Input(InputType::Url)) => self.locale.type_mismatch_url.clone(),
                _ => self.locale.bad_input.clone(),
            },
            ValidityFlag::BadInput => self.locale.bad_input.clone(),
            ValidityFlag::PatternMismatch => {
                if let Some(title) = ctx.title_hint.as_deref().filter(|t| !t.is_empty()) {
                    format!("{} {}", self.locale.pattern_mismatch, title)
                } else {
                    self.locale.pattern_mismatch.clone()
                }
            }
            ValidityFlag::TooLong => {
                let max_len = ctx.max_length.unwrap_or(0);
                format!(
                    "Please shorten this text to {} characters or less (you are currently using {} characters).",
                    max_len, ctx.current_utf16_len
                )
            }
            ValidityFlag::TooShort => {
                let min_len = ctx.min_length.unwrap_or(0);
                format!(
                    "Please lengthen this text to {} characters or more (you are currently using {} characters).",
                    min_len, ctx.current_utf16_len
                )
            }
            ValidityFlag::RangeUnderflow => {
                let min_s = ctx.min_bound.as_deref().unwrap_or("the minimum");
                format!("Value must be greater than or equal to {min_s}.")
            }
            ValidityFlag::RangeOverflow => {
                let max_s = ctx.max_bound.as_deref().unwrap_or("the maximum");
                format!("Value must be less than or equal to {max_s}.")
            }
            ValidityFlag::StepMismatch => {
                if let Some((low, high)) = &ctx.nearest_steps {
                    if low == high {
                        format!("Please enter a valid value. The nearest valid value is {low}.")
                    } else {
                        format!(
                            "Please enter a valid value. The two nearest valid values are {low} and {high}."
                        )
                    }
                } else {
                    "Please enter a valid value matching the step constraint.".to_string()
                }
            }
        }
    }
}

/// Complete constraint validation output for a single control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    pub will_validate: bool,
    pub validity: ValidityState,
    pub validation_message: String,
    pub nearest_step_values: Option<(String, String)>,
    pub pseudo_states: ControlPseudoStates,
}

impl ValidationReport {
    /// Returns `true` if the control passes constraint validation (`!will_validate || validity.valid()`).
    pub fn check_validity(&self) -> bool {
        !self.will_validate || self.validity.valid()
    }
}

/// Resolved CSS UI pseudo-classes for a form control (Selectors Level 4 / HTML §4.16).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ControlPseudoStates {
    pub valid: bool,
    pub invalid: bool,
    pub user_valid: bool,
    pub user_invalid: bool,
    pub in_range: bool,
    pub out_of_range: bool,
    pub required: bool,
    pub optional: bool,
    pub enabled: bool,
    pub disabled: bool,
    pub read_only: bool,
    pub read_write: bool,
    pub checked: bool,
    pub indeterminate: bool,
    pub placeholder_shown: bool,
    pub default_state: bool,
}

// ============================================================================
// Section 2: WHATWG Email & URL Validation (§4.10.5.1.4 / §4.10.5.1.5)
// ============================================================================

/// Validates a single email address against the WHATWG HTML Living Standard §4.10.5.1.5 ABNF:
/// `1*( atext / "." ) "@" label *( "." label )`
/// where `label = let-dig [ *( let-dig / "-" ) let-dig ]` (max 63 chars per label).
pub fn is_valid_whatwg_email(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 320 {
        return false;
    }
    let Some((local, domain)) = raw.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    if !local.bytes().all(is_whatwg_email_atext_or_dot) {
        return false;
    }
    is_valid_email_domain(domain)
}

#[inline]
fn is_whatwg_email_atext_or_dot(b: u8) -> bool {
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
}

fn is_valid_email_domain(domain: &str) -> bool {
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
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

/// Validates a comma-separated list of email addresses for `<input type="email" multiple>`.
/// Per WHATWG HTML, leading/trailing ASCII whitespace around each token is stripped, and
/// empty tokens (such as `"a@b.com,"` or `""`) are invalid when checking `typeMismatch`.
pub fn is_valid_whatwg_email_list(raw: &str, multiple: bool) -> bool {
    if !multiple {
        return is_valid_whatwg_email(raw);
    }
    for token in raw.split(',') {
        let trimmed = strip_leading_trailing_ascii_whitespace(token);
        if !is_valid_whatwg_email(trimmed) {
            return false;
        }
    }
    true
}

/// Splits a sanitized `<input type="email" multiple>` value into trimmed address tokens.
pub fn split_email_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(strip_leading_trailing_ascii_whitespace)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Validates an absolute URL against WHATWG URL / HTML `<input type="url">` rules (§4.10.5.1.4).
///
/// Requires a valid scheme (`ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`), rejects ASCII
/// control characters and unescaped spaces, and validates host/port/IPv6 syntax for special
/// schemes (`http`, `https`, `ws`, `wss`, `ftp`, `file`).
pub fn is_valid_whatwg_url(raw: &str) -> bool {
    let trimmed = strip_leading_trailing_ascii_whitespace(raw);
    if trimmed.is_empty() {
        return false;
    }
    // Reject ASCII control chars or internal whitespace / tabs / newlines.
    if trimmed
        .bytes()
        .any(|b| b < 0x20 || b == 0x7F || b == b' ')
    {
        return false;
    }
    let Some((scheme_raw, after_colon)) = trimmed.split_once(':') else {
        return false;
    };
    if !is_valid_url_scheme(scheme_raw) {
        return false;
    }
    let scheme = scheme_raw.to_ascii_lowercase();
    let is_special_network = matches!(
        scheme.as_str(),
        "http" | "https" | "ws" | "wss" | "ftp"
    );
    let is_special = is_special_network || scheme == "file";

    // Strip fragment and query before checking authority.
    let before_frag = after_colon.split('#').next().unwrap_or(after_colon);
    let before_query = before_frag.split('?').next().unwrap_or(before_frag);

    if is_special_network {
        // Special non-file schemes must start with `//` (after normalizing backslashes).
        let normalized_slashes = before_query.replace('\\', "/");
        let Some(rest) = normalized_slashes.strip_prefix("//") else {
            return false;
        };
        let authority = rest.split('/').next().unwrap_or(rest);
        if authority.is_empty() {
            return false;
        }
        return is_valid_url_authority(authority, true);
    }

    if is_special {
        // `file:` URLs may have `//host/path` or `/path` or `///path`.
        let normalized_slashes = before_query.replace('\\', "/");
        if let Some(rest) = normalized_slashes.strip_prefix("//") {
            let authority = rest.split('/').next().unwrap_or(rest);
            if !authority.is_empty() && !is_valid_url_authority(authority, false) {
                return false;
            }
        }
        return true;
    }

    // Non-special schemes (e.g., `mailto:user@example.com`, `data:text/plain,hi`, `urn:isbn:123`):
    // If authority `//...` is present, validate it; otherwise opaque path must be non-empty or query/frag present.
    if let Some(rest) = before_query.strip_prefix("//") {
        let authority = rest.split('/').next().unwrap_or(rest);
        if !authority.is_empty() && !is_valid_url_authority(authority, false) {
            return false;
        }
        return true;
    }
    !after_colon.is_empty()
}

fn is_valid_url_scheme(scheme: &str) -> bool {
    let bytes = scheme.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn is_valid_url_authority(authority: &str, require_host: bool) -> bool {
    // Strip optional userinfo (`user:pass@`).
    let host_port = match authority.rsplit_once('@') {
        Some((userinfo, hp)) => {
            if userinfo.bytes().any(|b| matches!(b, b'/' | b'?' | b'#' | b'\\')) {
                return false;
            }
            hp
        }
        None => authority,
    };

    if host_port.is_empty() {
        return !require_host;
    }

    if host_port.starts_with('[') {
        let Some(close_idx) = host_port.find(']') else {
            return false;
        };
        let ipv6 = &host_port[1..close_idx];
        if !is_valid_ipv6_host(ipv6) {
            return false;
        }
        let remainder = &host_port[close_idx + 1..];
        if remainder.is_empty() {
            return true;
        }
        let Some(port_str) = remainder.strip_prefix(':') else {
            return false;
        };
        return is_valid_port(port_str);
    }

    let (host, port_opt) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };

    if host.is_empty() {
        return false;
    }
    if let Some(port_str) = port_opt
        && !is_valid_port(port_str)
    {
        return false;
    }
    is_valid_url_reg_name_or_ipv4(host)
}

fn is_valid_port(port_str: &str) -> bool {
    if port_str.is_empty() {
        return true;
    }
    if !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    port_str.parse::<u16>().is_ok()
}

fn is_valid_url_reg_name_or_ipv4(host: &str) -> bool {
    // Forbidden host code points per WHATWG URL §3.1:
    // U+0000, U+0009, U+000A, U+000D, U+0020, `#`, `/`, `:`, `<`, `>`, `?`, `@`, `[`, `\`, `]`, `^`, `|`
    if host.is_empty() || host.starts_with('.') {
        return false;
    }
    for ch in host.chars() {
        if ch.is_ascii() {
            let b = ch as u8;
            if b <= 0x20
                || b == 0x7F
                || matches!(
                    b,
                    b'#' | b'/' | b':' | b'<' | b'>' | b'?' | b'@' | b'[' | b'\\' | b']' | b'^' | b'|'
                )
            {
                return false;
            }
        }
    }
    // Check percent-encoding validity when `%` appears.
    let bytes = host.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    // If all segments look numeric (ends in number), validate IPv4 syntax.
    if looks_like_ipv4_host(host) {
        return parse_whatwg_ipv4(host).is_some();
    }
    true
}

fn looks_like_ipv4_host(host: &str) -> bool {
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    let Some(last) = trimmed.rsplit('.').next() else {
        return false;
    };
    !last.is_empty()
        && (last.bytes().all(|b| b.is_ascii_digit())
            || last.starts_with("0x")
            || last.starts_with("0X"))
}

fn parse_whatwg_ipv4(host: &str) -> Option<u32> {
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for part in &parts {
        if part.is_empty() {
            return None;
        }
        let val = parse_ipv4_number(part)?;
        nums.push(val);
    }
    for &n in &nums[..nums.len() - 1] {
        if n > 255 {
            return None;
        }
    }
    let last = *nums.last()?;
    let max_last = 256u64.pow((5 - nums.len()) as u32);
    if last >= max_last {
        return None;
    }
    let mut ip = last as u32;
    for (idx, &n) in nums[..nums.len() - 1].iter().enumerate() {
        let shift = 8 * (3 - idx);
        ip += (n as u32) << shift;
    }
    Some(ip)
}

fn parse_ipv4_number(part: &str) -> Option<u64> {
    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u64::from_str_radix(hex, 16).ok();
    }
    if part.len() > 1 && part.starts_with('0') {
        if !part.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return None;
        }
        return u64::from_str_radix(&part[1..], 8).ok();
    }
    if !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

fn is_valid_ipv6_host(addr: &str) -> bool {
    if addr.is_empty() {
        return false;
    }
    if addr == "::" {
        return true;
    }
    let mut double_colon_parts = addr.split("::");
    let left = double_colon_parts.next().unwrap_or("");
    let right = double_colon_parts.next();
    if double_colon_parts.next().is_some() {
        return false; // At most one `::`
    }

    let left_groups: Vec<&str> = if left.is_empty() {
        Vec::new()
    } else {
        left.split(':').collect()
    };
    let right_groups: Vec<&str> = match right {
        Some("") => Vec::new(),
        Some(r) => r.split(':').collect(),
        None => Vec::new(),
    };

    if right.is_none() {
        validate_ipv6_groups(&left_groups, 8, true)
    } else {
        let total = left_groups.len() + right_groups.len();
        if total >= 8 {
            return false;
        }
        let left_ok = validate_ipv6_groups(&left_groups, left_groups.len(), right_groups.is_empty());
        let right_ok = validate_ipv6_groups(&right_groups, right_groups.len(), true);
        left_ok && right_ok
    }
}

fn validate_ipv6_groups(groups: &[&str], expected_exact: usize, allow_trailing_ipv4: bool) -> bool {
    if groups.is_empty() {
        return expected_exact == 0;
    }
    let mut piece_count = 0usize;
    for (idx, &g) in groups.iter().enumerate() {
        if g.is_empty() {
            return false;
        }
        let is_last = idx + 1 == groups.len();
        if is_last && allow_trailing_ipv4 && g.contains('.') {
            if parse_whatwg_ipv4_dotted_decimal(g).is_none() {
                return false;
            }
            piece_count += 2;
        } else {
            if g.len() > 4 || !g.bytes().all(|b| b.is_ascii_hexdigit()) {
                return false;
            }
            piece_count += 1;
        }
    }
    if allow_trailing_ipv4 {
        piece_count == expected_exact || groups.last().is_some_and(|g| g.contains('.')) && piece_count == expected_exact + 1
    } else {
        piece_count == expected_exact
    }
}

fn parse_whatwg_ipv4_dotted_decimal(s: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut out = [0u8; 4];
    for (i, p) in parts.iter().enumerate() {
        if p.is_empty() || (p.len() > 1 && p.starts_with('0')) {
            return None;
        }
        out[i] = p.parse::<u8>().ok()?;
    }
    Some(out)
}

// ============================================================================
// Section 3: ECMAScript `RegExp(..., "u")` Anchored Matcher for `patternMismatch`
// ============================================================================

/// Error returned when an `<input pattern="...">` attribute fails ECMAScript `u`-mode compilation.
/// Per WHATWG HTML §4.10.5.3.7, an invalid `pattern` is ignored (does not cause `patternMismatch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegExpCompileError {
    pub message: String,
    pub offset: usize,
}

impl fmt::Display for RegExpCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RegExp compile error at byte {}: {}", self.offset, self.message)
    }
}

impl std::error::Error for RegExpCompileError {}

/// Outcome of testing a value against an HTML `pattern` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternMatchResult {
    /// Input value matches `^(?:pattern)$` under the `u` flag.
    Matched,
    /// Input value does not match `^(?:pattern)$`.
    Mismatched,
    /// `pattern` failed `u`-mode compilation, so constraint validation ignores it.
    InvalidPatternIgnored,
}

/// Unicode property class identifiers supported in ECMAScript `u`-mode `\p{...}` / `\P{...}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnicodeProp {
    Letter,
    UppercaseLetter,
    LowercaseLetter,
    TitlecaseLetter,
    Number,
    DecimalNumber,
    Punctuation,
    Symbol,
    Separator,
    Whitespace,
    Ascii,
    Alphabetic,
    HexDigit,
}

impl UnicodeProp {
    fn parse(name: &str) -> Option<Self> {
        let key = name.trim();
        match key {
            "L" | "Letter" | "General_Category=Letter" => Some(Self::Letter),
            "Lu" | "Uppercase_Letter" => Some(Self::UppercaseLetter),
            "Ll" | "Lowercase_Letter" => Some(Self::LowercaseLetter),
            "Lt" | "Titlecase_Letter" => Some(Self::TitlecaseLetter),
            "N" | "Number" => Some(Self::Number),
            "Nd" | "Decimal_Number" => Some(Self::DecimalNumber),
            "P" | "Punctuation" => Some(Self::Punctuation),
            "S" | "Symbol" => Some(Self::Symbol),
            "Z" | "Separator" => Some(Self::Separator),
            "White_Space" | "space" => Some(Self::Whitespace),
            "ASCII" => Some(Self::Ascii),
            "Alphabetic" => Some(Self::Alphabetic),
            "ASCII_Hex_Digit" | "Hex_Digit" => Some(Self::HexDigit),
            _ => None,
        }
    }

    fn matches(self, ch: char) -> bool {
        match self {
            Self::Letter => ch.is_alphabetic(),
            Self::UppercaseLetter => ch.is_uppercase(),
            Self::LowercaseLetter => ch.is_lowercase(),
            Self::TitlecaseLetter => ch.is_alphabetic() && !ch.is_lowercase() && !ch.is_uppercase(),
            Self::Number | Self::DecimalNumber => ch.is_numeric(),
            Self::Punctuation => ch.is_ascii_punctuation() || (!ch.is_alphanumeric() && !ch.is_whitespace() && !ch.is_control()),
            Self::Symbol => matches!(ch, '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~' | '$'),
            Self::Separator | Self::Whitespace => ch.is_whitespace(),
            Self::Ascii => ch.is_ascii(),
            Self::Alphabetic => ch.is_alphabetic(),
            Self::HexDigit => ch.is_ascii_hexdigit(),
        }
    }
}

/// Built-in shorthand character classes (`\d`, `\w`, `\s`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClassEscape {
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
    UnicodeProp { prop: UnicodeProp, negated: bool },
}

impl CharClassEscape {
    fn matches(self, ch: char) -> bool {
        match self {
            Self::Digit => ch.is_ascii_digit(),
            Self::NonDigit => !ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::NonWord => !(ch.is_ascii_alphanumeric() || ch == '_'),
            Self::Space => is_ecma_whitespace(ch),
            Self::NonSpace => !is_ecma_whitespace(ch),
            Self::UnicodeProp { prop, negated } => prop.matches(ch) ^ negated,
        }
    }
}

#[inline]
fn is_ecma_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n'
            | '\x0B'
            | '\x0C'
            | '\r'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

#[inline]
fn is_ecma_line_terminator(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// An item inside a bracketed character class `[...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Escape(CharClassEscape),
}

impl ClassItem {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Single(c) => *c == ch,
            Self::Range(lo, hi) => (*lo..=*hi).contains(&ch),
            Self::Escape(esc) => esc.matches(ch),
        }
    }
}

/// Bracketed character class `[...]` or `[^...]`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CharClass {
    negated: bool,
    items: Vec<ClassItem>,
}

impl CharClass {
    fn matches(&self, ch: char) -> bool {
        let hit = self.items.iter().any(|it| it.matches(ch));
        hit ^ self.negated
    }
}

/// Assertion types in ECMAScript RegExp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssertionKind {
    StartOfInput,
    EndOfInput,
    WordBoundary,
    NonWordBoundary,
}

/// AST node for ECMAScript `u`-mode regular expressions.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RegexNode {
    Empty,
    Literal(char),
    AnyChar,
    EscapeClass(CharClassEscape),
    Class(CharClass),
    Assertion(AssertionKind),
    Backref(usize),
    Concat(Vec<RegexNode>),
    Alt(Vec<RegexNode>),
    Group {
        capture_index: Option<usize>,
        node: Box<RegexNode>,
    },
    Lookaround {
        positive: bool,
        ahead: bool,
        node: Box<RegexNode>,
    },
    Repeat {
        node: Box<RegexNode>,
        bounds: RepeatBounds,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RepeatBounds {
    min: usize,
    max: Option<usize>,
    greedy: bool,
}

/// Compiled ECMAScript `RegExp(..., "u")` anchored to `^(?:pattern)$` per WHATWG HTML `pattern` spec.
#[derive(Debug, Clone)]
pub struct EcmaRegExp {
    source: String,
    ast: RegexNode,
    capture_count: usize,
}

impl EcmaRegExp {
    /// Compiles `pattern` wrapped as `^(?:<pattern>)$` using ECMAScript Unicode (`u`) mode rules.
    pub fn compile_html_pattern(pattern: &str) -> Result<Self, RegExpCompileError> {
        let mut parser = RegExpParser::new(pattern);
        let inner = parser.parse_disjunction()?;
        if parser.pos < parser.chars.len() {
            return Err(RegExpCompileError {
                message: "unexpected trailing token".to_string(),
                offset: parser.byte_offset(),
            });
        }
        // Validate backreferences do not exceed capture_count (required in `u` mode).
        validate_backrefs(&inner, parser.capture_count)?;
        let anchored = RegexNode::Concat(vec![
            RegexNode::Assertion(AssertionKind::StartOfInput),
            RegexNode::Group {
                capture_index: None,
                node: Box::new(inner),
            },
            RegexNode::Assertion(AssertionKind::EndOfInput),
        ]);
        Ok(Self {
            source: pattern.to_string(),
            ast: anchored,
            capture_count: parser.capture_count,
        })
    }

    /// Returns the original `pattern` attribute string.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns `true` if the entire input string `value` matches `^(?:pattern)$`.
    pub fn is_full_match(&self, value: &str) -> bool {
        let chars: Vec<char> = value.chars().collect();
        let mut vm = RegExpVm {
            chars: &chars,
            captures: vec![None; self.capture_count],
            steps: 0,
            max_steps: (chars.len() + 1).saturating_mul(256).max(65_536),
        };
        vm.eval(&self.ast, 0, &|_, _| true)
    }

    /// Evaluates an HTML `<input pattern="...">` constraint for `value`.
    pub fn check_html_pattern(pattern: &str, value: &str) -> PatternMatchResult {
        match Self::compile_html_pattern(pattern) {
            Ok(re) => {
                if re.is_full_match(value) {
                    PatternMatchResult::Matched
                } else {
                    PatternMatchResult::Mismatched
                }
            }
            Err(_) => PatternMatchResult::InvalidPatternIgnored,
        }
    }
}

fn validate_backrefs(node: &RegexNode, total_captures: usize) -> Result<(), RegExpCompileError> {
    match node {
        RegexNode::Backref(idx) => {
            if *idx == 0 || *idx > total_captures {
                return Err(RegExpCompileError {
                    message: format!("invalid backreference \\{idx} in Unicode RegExp"),
                    offset: 0,
                });
            }
            Ok(())
        }
        RegexNode::Concat(items) | RegexNode::Alt(items) => {
            for item in items {
                validate_backrefs(item, total_captures)?;
            }
            Ok(())
        }
        RegexNode::Group { node, .. }
        | RegexNode::Lookaround { node, .. }
        | RegexNode::Repeat { node, .. } => validate_backrefs(node, total_captures),
        _ => Ok(()),
    }
}

struct RegExpParser {
    chars: Vec<(usize, char)>,
    pos: usize,
    capture_count: usize,
    named_groups: HashMap<String, usize>,
}

impl RegExpParser {
    fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.char_indices().collect(),
            pos: 0,
            capture_count: 0,
            named_groups: HashMap::new(),
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).map(|&(_, c)| c)
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).map(|&(_, c)| c)
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn byte_offset(&self) -> usize {
        self.chars
            .get(self.pos)
            .map(|&(b, _)| b)
            .unwrap_or_else(|| self.chars.last().map(|&(b, c)| b + c.len_utf8()).unwrap_or(0))
    }

    fn err(&self, msg: impl Into<String>) -> RegExpCompileError {
        RegExpCompileError {
            message: msg.into(),
            offset: self.byte_offset(),
        }
    }

    fn parse_disjunction(&mut self) -> Result<RegexNode, RegExpCompileError> {
        let mut branches = vec![self.parse_alternative()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_alternative()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap_or(RegexNode::Empty))
        } else {
            Ok(RegexNode::Alt(branches))
        }
    }

    fn parse_alternative(&mut self) -> Result<RegexNode, RegExpCompileError> {
        let mut terms = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            terms.push(self.parse_term()?);
        }
        match terms.len() {
            0 => Ok(RegexNode::Empty),
            1 => Ok(terms.pop().unwrap_or(RegexNode::Empty)),
            _ => Ok(RegexNode::Concat(terms)),
        }
    }

    fn parse_term(&mut self) -> Result<RegexNode, RegExpCompileError> {
        let atom = match self.peek() {
            Some('^') => {
                self.pos += 1;
                return Ok(RegexNode::Assertion(AssertionKind::StartOfInput));
            }
            Some('$') => {
                self.pos += 1;
                return Ok(RegexNode::Assertion(AssertionKind::EndOfInput));
            }
            Some('\\') => {
                let node = self.parse_escape_atom()?;
                if matches!(node, RegexNode::Assertion(_)) {
                    return Ok(node);
                }
                node
            }
            Some('.') => {
                self.pos += 1;
                RegexNode::AnyChar
            }
            Some('[') => self.parse_char_class()?,
            Some('(') => self.parse_group()?,
            Some(c @ ('*' | '+' | '?' | '{')) => {
                if c == '{' {
                    return Err(self.err("lone '{' quantifier without preceding atom in u-mode"));
                }
                return Err(self.err(format!("nothing to repeat before '{c}'")));
            }
            Some('}') | Some(']') => {
                let c = self.next_char().unwrap_or('}');
                return Err(self.err(format!("unexpected '{c}' in Unicode RegExp")));
            }
            Some(_) => {
                let c = self.next_char().unwrap_or('\0');
                RegexNode::Literal(c)
            }
            None => return Err(self.err("unexpected end of pattern")),
        };

        // Parse optional quantifier.
        if let Some((min, max)) = self.try_parse_quantifier()? {
            if matches!(atom, RegexNode::Lookaround { .. }) {
                return Err(self.err("quantifier cannot follow lookaround in Unicode RegExp"));
            }
            let greedy = if self.peek() == Some('?') {
                self.pos += 1;
                false
            } else {
                true
            };
            Ok(RegexNode::Repeat {
                node: Box::new(atom),
                bounds: RepeatBounds { min, max, greedy },
            })
        } else {
            Ok(atom)
        }
    }

    fn try_parse_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, RegExpCompileError> {
        match self.peek() {
            Some('*') => {
                self.pos += 1;
                Ok(Some((0, None)))
            }
            Some('+') => {
                self.pos += 1;
                Ok(Some((1, None)))
            }
            Some('?') => {
                self.pos += 1;
                Ok(Some((0, Some(1))))
            }
            Some('{') => {
                let saved = self.pos;
                self.pos += 1;
                let min = match self.parse_decimal_digits() {
                    Some(n) => n,
                    None => {
                        self.pos = saved;
                        return Err(self.err("invalid incomplete quantifier '{' in Unicode RegExp"));
                    }
                };
                let max = if self.peek() == Some(',') {
                    self.pos += 1;
                    if self.peek() == Some('}') {
                        None
                    } else {
                        match self.parse_decimal_digits() {
                            Some(m) => {
                                if m < min {
                                    return Err(self.err("quantifier numbers out of order"));
                                }
                                Some(m)
                            }
                            None => return Err(self.err("invalid quantifier upper bound")),
                        }
                    }
                } else {
                    Some(min)
                };
                if self.peek() != Some('}') {
                    return Err(self.err("unterminated '{...}' quantifier in Unicode RegExp"));
                }
                self.pos += 1;
                Ok(Some((min, max)))
            }
            _ => Ok(None),
        }
    }

    fn parse_decimal_digits(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut val: usize = 0;
        while let Some(ch) = self.peek() {
            if let Some(d) = ch.to_digit(10) {
                val = val.saturating_mul(10).saturating_add(d as usize);
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            None
        } else {
            Some(val)
        }
    }

    fn parse_group(&mut self) -> Result<RegexNode, RegExpCompileError> {
        self.pos += 1; // consume '('
        if self.peek() == Some('?') {
            self.pos += 1;
            match self.peek() {
                Some(':') => {
                    self.pos += 1;
                    let inner = self.parse_disjunction()?;
                    self.expect_close_paren()?;
                    return Ok(RegexNode::Group {
                        capture_index: None,
                        node: Box::new(inner),
                    });
                }
                Some('=') => {
                    self.pos += 1;
                    let inner = self.parse_disjunction()?;
                    self.expect_close_paren()?;
                    return Ok(RegexNode::Lookaround {
                        positive: true,
                        ahead: true,
                        node: Box::new(inner),
                    });
                }
                Some('!') => {
                    self.pos += 1;
                    let inner = self.parse_disjunction()?;
                    self.expect_close_paren()?;
                    return Ok(RegexNode::Lookaround {
                        positive: false,
                        ahead: true,
                        node: Box::new(inner),
                    });
                }
                Some('<') => {
                    self.pos += 1;
                    match self.peek() {
                        Some('=') => {
                            self.pos += 1;
                            let inner = self.parse_disjunction()?;
                            self.expect_close_paren()?;
                            return Ok(RegexNode::Lookaround {
                                positive: true,
                                ahead: false,
                                node: Box::new(inner),
                            });
                        }
                        Some('!') => {
                            self.pos += 1;
                            let inner = self.parse_disjunction()?;
                            self.expect_close_paren()?;
                            return Ok(RegexNode::Lookaround {
                                positive: false,
                                ahead: false,
                                node: Box::new(inner),
                            });
                        }
                        _ => {
                            let name = self.parse_group_name()?;
                            let idx = self.capture_count;
                            self.capture_count += 1;
                            if self.named_groups.insert(name, idx).is_some() {
                                return Err(self.err("duplicate capture group name"));
                            }
                            let inner = self.parse_disjunction()?;
                            self.expect_close_paren()?;
                            return Ok(RegexNode::Group {
                                capture_index: Some(idx),
                                node: Box::new(inner),
                            });
                        }
                    }
                }
                _ => return Err(self.err("unsupported '(?...)' group modifier")),
            }
        }
        let idx = self.capture_count;
        self.capture_count += 1;
        let inner = self.parse_disjunction()?;
        self.expect_close_paren()?;
        Ok(RegexNode::Group {
            capture_index: Some(idx),
            node: Box::new(inner),
        })
    }

    fn expect_close_paren(&mut self) -> Result<(), RegExpCompileError> {
        if self.next_char() != Some(')') {
            return Err(self.err("unterminated group '('"));
        }
        Ok(())
    }

    fn parse_group_name(&mut self) -> Result<String, RegExpCompileError> {
        let mut name = String::new();
        while let Some(ch) = self.next_char() {
            if ch == '>' {
                if name.is_empty() {
                    return Err(self.err("empty capture group name"));
                }
                return Ok(name);
            }
            if ch.is_alphanumeric() || ch == '_' || ch == '$' {
                name.push(ch);
            } else {
                return Err(self.err("invalid character in capture group name"));
            }
        }
        Err(self.err("unterminated capture group name"))
    }

    fn parse_escape_atom(&mut self) -> Result<RegexNode, RegExpCompileError> {
        self.pos += 1; // consume '\'
        let Some(ch) = self.next_char() else {
            return Err(self.err("trailing backslash in pattern"));
        };
        match ch {
            'b' => Ok(RegexNode::Assertion(AssertionKind::WordBoundary)),
            'B' => Ok(RegexNode::Assertion(AssertionKind::NonWordBoundary)),
            'd' => Ok(RegexNode::EscapeClass(CharClassEscape::Digit)),
            'D' => Ok(RegexNode::EscapeClass(CharClassEscape::NonDigit)),
            'w' => Ok(RegexNode::EscapeClass(CharClassEscape::Word)),
            'W' => Ok(RegexNode::EscapeClass(CharClassEscape::NonWord)),
            's' => Ok(RegexNode::EscapeClass(CharClassEscape::Space)),
            'S' => Ok(RegexNode::EscapeClass(CharClassEscape::NonSpace)),
            'p' | 'P' => {
                let negated = ch == 'P';
                let prop = self.parse_unicode_property_name()?;
                Ok(RegexNode::EscapeClass(CharClassEscape::UnicodeProp {
                    prop,
                    negated,
                }))
            }
            'k' => {
                if self.next_char() != Some('<') {
                    return Err(self.err("expected '<' after '\\k' in Unicode RegExp"));
                }
                let name = self.parse_group_name()?;
                let Some(&idx) = self.named_groups.get(&name) else {
                    return Err(self.err(format!("unknown named backreference '{name}'")));
                };
                Ok(RegexNode::Backref(idx + 1))
            }
            '1'..='9' => {
                let mut idx = ch.to_digit(10).unwrap_or(0) as usize;
                while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                    idx = idx.saturating_mul(10).saturating_add(d as usize);
                    self.pos += 1;
                }
                Ok(RegexNode::Backref(idx))
            }
            _ => {
                let decoded = self.parse_char_escape_after_slash(ch, false)?;
                Ok(RegexNode::Literal(decoded))
            }
        }
    }

    fn parse_unicode_property_name(&mut self) -> Result<UnicodeProp, RegExpCompileError> {
        if self.next_char() != Some('{') {
            return Err(self.err("expected '{' after \\p or \\P"));
        }
        let mut raw = String::new();
        while let Some(c) = self.next_char() {
            if c == '}' {
                return UnicodeProp::parse(&raw)
                    .ok_or_else(|| self.err(format!("unknown Unicode property '{raw}'")));
            }
            raw.push(c);
        }
        Err(self.err("unterminated Unicode property escape"))
    }

    fn parse_char_escape_after_slash(
        &mut self,
        ch: char,
        in_class: bool,
    ) -> Result<char, RegExpCompileError> {
        match ch {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'f' => Ok('\x0C'),
            'v' => Ok('\x0B'),
            '0' => {
                if self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    return Err(self.err("octal or non-zero \\0N escape forbidden in Unicode RegExp"));
                }
                Ok('\0')
            }
            'c' => {
                let Some(ctrl) = self.next_char() else {
                    return Err(self.err("incomplete \\c escape"));
                };
                if !ctrl.is_ascii_alphabetic() {
                    return Err(self.err("invalid \\c control escape in Unicode RegExp"));
                }
                let code = (ctrl as u32) % 32;
                Ok(char::from_u32(code).unwrap_or('\0'))
            }
            'x' => {
                let val = self.parse_hex_digits(2)?;
                char::from_u32(val).ok_or_else(|| self.err("invalid \\xHH scalar"))
            }
            'u' => {
                if self.peek() == Some('{') {
                    self.pos += 1;
                    let mut val: u32 = 0;
                    let mut count = 0usize;
                    while let Some(c) = self.peek() {
                        if c == '}' {
                            break;
                        }
                        let Some(d) = c.to_digit(16) else {
                            return Err(self.err("invalid hex digit in \\u{...}"));
                        };
                        val = val
                            .checked_mul(16)
                            .and_then(|v| v.checked_add(d))
                            .ok_or_else(|| self.err("code point overflow in \\u{...}"))?;
                        if val > 0x10_FFFF {
                            return Err(self.err("code point > 0x10FFFF in \\u{...}"));
                        }
                        count += 1;
                        self.pos += 1;
                    }
                    if count == 0 || self.next_char() != Some('}') {
                        return Err(self.err("invalid or unterminated \\u{...} escape"));
                    }
                    char::from_u32(val).ok_or_else(|| self.err("surrogate code point in \\u{...}"))
                } else {
                    let hi = self.parse_hex_digits(4)?;
                    if (0xD800..=0xDBFF).contains(&hi)
                        && self.peek() == Some('\\')
                        && self.peek_at(1) == Some('u')
                        && self.peek_at(2) != Some('{')
                    {
                        let saved = self.pos;
                        self.pos += 2;
                        if let Ok(lo) = self.parse_hex_digits(4)
                            && (0xDC00..=0xDFFF).contains(&lo)
                        {
                            let cp = 0x10000 + (((hi - 0xD800) << 10) | (lo - 0xDC00));
                            return char::from_u32(cp)
                                .ok_or_else(|| self.err("invalid surrogate pair"));
                        }
                        self.pos = saved;
                    }
                    char::from_u32(hi)
                        .ok_or_else(|| self.err("lone surrogate forbidden in Unicode RegExp"))
                }
            }
            // SyntaxCharacter escapes (`^ $ \ . * + ? ( ) [ ] { } | /`), plus `-` inside classes.
            '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
            | '/' => Ok(ch),
            '-' if in_class => Ok('-'),
            // In Unicode (`u`) mode, arbitrary identity escapes like `\a` or `\_` are SyntaxErrors!
            _ => Err(self.err(format!("invalid identity escape '\\{ch}' in Unicode RegExp"))),
        }
    }

    fn parse_hex_digits(&mut self, len: usize) -> Result<u32, RegExpCompileError> {
        let mut val = 0u32;
        for _ in 0..len {
            let Some(c) = self.next_char() else {
                return Err(self.err("unexpected end in hex escape"));
            };
            let Some(d) = c.to_digit(16) else {
                return Err(self.err(format!("invalid hex digit '{c}'")));
            };
            val = (val << 4) | d;
        }
        Ok(val)
    }

    fn parse_char_class(&mut self) -> Result<RegexNode, RegExpCompileError> {
        self.pos += 1; // consume '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };

        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == ']' {
                self.pos += 1;
                return Ok(RegexNode::Class(CharClass { negated, items }));
            }
            let first = self.parse_class_atom()?;
            if self.peek() == Some('-') && self.peek_at(1) != Some(']') {
                self.pos += 1; // consume '-'
                let second = self.parse_class_atom()?;
                match (first, second) {
                    (ClassItem::Single(lo), ClassItem::Single(hi)) => {
                        if lo > hi {
                            return Err(self.err("character class range out of order"));
                        }
                        items.push(ClassItem::Range(lo, hi));
                    }
                    _ => return Err(self.err("character class escape cannot form a range in u-mode")),
                }
            } else {
                items.push(first);
            }
        }
        Err(self.err("unterminated character class '['"))
    }

    fn parse_class_atom(&mut self) -> Result<ClassItem, RegExpCompileError> {
        let ch = self.next_char().ok_or_else(|| self.err("unterminated character class"))?;
        if ch != '\\' {
            return Ok(ClassItem::Single(ch));
        }
        let esc = self.next_char().ok_or_else(|| self.err("trailing backslash in class"))?;
        match esc {
            'd' => Ok(ClassItem::Escape(CharClassEscape::Digit)),
            'D' => Ok(ClassItem::Escape(CharClassEscape::NonDigit)),
            'w' => Ok(ClassItem::Escape(CharClassEscape::Word)),
            'W' => Ok(ClassItem::Escape(CharClassEscape::NonWord)),
            's' => Ok(ClassItem::Escape(CharClassEscape::Space)),
            'S' => Ok(ClassItem::Escape(CharClassEscape::NonSpace)),
            'b' => Ok(ClassItem::Single('\x08')),
            '-' => Ok(ClassItem::Single('-')),
            'p' | 'P' => {
                let negated = esc == 'P';
                let prop = self.parse_unicode_property_name()?;
                Ok(ClassItem::Escape(CharClassEscape::UnicodeProp {
                    prop,
                    negated,
                }))
            }
            _ => Ok(ClassItem::Single(self.parse_char_escape_after_slash(esc, true)?)),
        }
    }
}

struct RegExpVm<'a> {
    chars: &'a [char],
    captures: Vec<Option<(usize, usize)>>,
    steps: usize,
    max_steps: usize,
}

impl<'a> RegExpVm<'a> {
    fn is_word_char(&self, idx: isize) -> bool {
        if idx < 0 || (idx as usize) >= self.chars.len() {
            return false;
        }
        let ch = self.chars[idx as usize];
        ch.is_ascii_alphanumeric() || ch == '_'
    }

    fn eval(
        &mut self,
        node: &RegexNode,
        pos: usize,
        cont: &dyn Fn(&mut Self, usize) -> bool,
    ) -> bool {
        self.steps += 1;
        if self.steps > self.max_steps {
            return false;
        }
        match node {
            RegexNode::Empty => cont(self, pos),
            RegexNode::Literal(expected) => {
                if self.chars.get(pos) == Some(expected) {
                    cont(self, pos + 1)
                } else {
                    false
                }
            }
            RegexNode::AnyChar => {
                if let Some(&ch) = self.chars.get(pos)
                    && !is_ecma_line_terminator(ch)
                {
                    return cont(self, pos + 1);
                }
                false
            }
            RegexNode::EscapeClass(esc) => {
                if let Some(&ch) = self.chars.get(pos)
                    && esc.matches(ch)
                {
                    return cont(self, pos + 1);
                }
                false
            }
            RegexNode::Class(cc) => {
                if let Some(&ch) = self.chars.get(pos)
                    && cc.matches(ch)
                {
                    return cont(self, pos + 1);
                }
                false
            }
            RegexNode::Assertion(kind) => {
                let ok = match kind {
                    AssertionKind::StartOfInput => pos == 0,
                    AssertionKind::EndOfInput => pos == self.chars.len(),
                    AssertionKind::WordBoundary => {
                        self.is_word_char(pos as isize - 1) != self.is_word_char(pos as isize)
                    }
                    AssertionKind::NonWordBoundary => {
                        self.is_word_char(pos as isize - 1) == self.is_word_char(pos as isize)
                    }
                };
                if ok { cont(self, pos) } else { false }
            }
            RegexNode::Backref(one_based) => {
                let idx = one_based.saturating_sub(1);
                let Some(Some((start, end))) = self.captures.get(idx).copied() else {
                    return cont(self, pos);
                };
                let slice = &self.chars[start..end];
                if pos + slice.len() <= self.chars.len()
                    && &self.chars[pos..pos + slice.len()] == slice
                {
                    cont(self, pos + slice.len())
                } else {
                    false
                }
            }
            RegexNode::Concat(items) => self.eval_seq(items, pos, cont),
            RegexNode::Alt(branches) => {
                let saved_caps = self.captures.clone();
                for branch in branches {
                    if self.eval(branch, pos, cont) {
                        return true;
                    }
                    self.captures.clone_from(&saved_caps);
                }
                false
            }
            RegexNode::Group {
                capture_index: None,
                node,
            } => self.eval(node, pos, cont),
            RegexNode::Group {
                capture_index: Some(cap_idx),
                node,
            } => {
                let idx = *cap_idx;
                let prev = self.captures.get(idx).copied().flatten();
                let start = pos;
                let wrapped = |vm: &mut Self, end_pos: usize| {
                    if idx < vm.captures.len() {
                        vm.captures[idx] = Some((start, end_pos));
                    }
                    cont(vm, end_pos)
                };
                if self.eval(node, pos, &wrapped) {
                    true
                } else {
                    if idx < self.captures.len() {
                        self.captures[idx] = prev;
                    }
                    false
                }
            }
            RegexNode::Lookaround {
                positive,
                ahead,
                node,
            } => {
                let matched = if *ahead {
                    let saved = self.captures.clone();
                    let ok = self.eval(node, pos, &|_, _| true);
                    if !ok {
                        self.captures = saved;
                    }
                    ok
                } else {
                    let mut ok = false;
                    for start in (0..=pos).rev() {
                        let saved = self.captures.clone();
                        if self.eval(node, start, &|_, end| end == pos) {
                            ok = true;
                            break;
                        }
                        self.captures = saved;
                    }
                    ok
                };
                if matched == *positive {
                    cont(self, pos)
                } else {
                    false
                }
            }
            RegexNode::Repeat { node, bounds } => {
                self.eval_repeat(node, *bounds, 0, pos, cont)
            }
        }
    }

    fn eval_seq(
        &mut self,
        items: &[RegexNode],
        pos: usize,
        cont: &dyn Fn(&mut Self, usize) -> bool,
    ) -> bool {
        let Some((first, rest)) = items.split_first() else {
            return cont(self, pos);
        };
        if rest.is_empty() {
            return self.eval(first, pos, cont);
        }
        self.eval(first, pos, &|vm, next_pos| vm.eval_seq(rest, next_pos, cont))
    }

    fn eval_repeat(
        &mut self,
        node: &RegexNode,
        bounds: RepeatBounds,
        count: usize,
        pos: usize,
        cont: &dyn Fn(&mut Self, usize) -> bool,
    ) -> bool {
        if let Some(m) = bounds.max
            && count >= m
        {
            return cont(self, pos);
        }
        if count < bounds.min {
            return self.eval(node, pos, &|vm, next_pos| {
                vm.eval_repeat(node, bounds, count + 1, next_pos, cont)
            });
        }
        if bounds.greedy {
            let saved = self.captures.clone();
            let took_more = self.eval(node, pos, &|vm, next_pos| {
                if next_pos == pos {
                    return false;
                }
                vm.eval_repeat(node, bounds, count + 1, next_pos, cont)
            });
            if took_more {
                return true;
            }
            self.captures = saved;
            cont(self, pos)
        } else {
            let saved = self.captures.clone();
            if cont(self, pos) {
                return true;
            }
            self.captures = saved;
            self.eval(node, pos, &|vm, next_pos| {
                if next_pos == pos {
                    return false;
                }
                vm.eval_repeat(node, bounds, count + 1, next_pos, cont)
            })
        }
    }
}

// ============================================================================
// Section 4: IEEE-Safe Exact Decimal Math & Step Arithmetic
// ============================================================================

/// Error returned when parsing an `ExactDecimal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecimalError {
    Empty,
    InvalidSyntax,
    Overflow,
    DivisionByZero,
}

impl fmt::Display for DecimalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty decimal string"),
            Self::InvalidSyntax => write!(f, "invalid decimal syntax"),
            Self::Overflow => write!(f, "decimal overflow"),
            Self::DivisionByZero => write!(f, "division by zero"),
        }
    }
}

impl std::error::Error for DecimalError {}

/// Exact arbitrary-scale base-10 decimal (`mantissa * 10^(-scale)`), avoiding IEEE-754
/// binary rounding errors (`0.1 + 0.2 != 0.3`, `(0.3 - 0.1) % 0.1 != 0`) in HTML5
/// `stepMismatch`, `stepUp(n)`, and `stepDown(n)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExactDecimal {
    pub mantissa: i128,
    pub scale: u32,
}

impl ExactDecimal {
    pub const ZERO: Self = Self {
        mantissa: 0,
        scale: 0,
    };
    pub const ONE: Self = Self {
        mantissa: 1,
        scale: 0,
    };

    /// Constructs a normalized `ExactDecimal` from `mantissa * 10^(-scale)`.
    pub fn new(mantissa: i128, scale: u32) -> Self {
        let mut d = Self { mantissa, scale };
        d.normalize();
        d
    }

    /// Constructs an integer `ExactDecimal`.
    pub const fn from_i64(v: i64) -> Self {
        Self {
            mantissa: v as i128,
            scale: 0,
        }
    }

    /// Constructs an integer `ExactDecimal` from `i128`.
    pub fn from_i128(v: i128) -> Self {
        Self::new(v, 0)
    }

    /// Parses an HTML floating-point number string into an `ExactDecimal`.
    /// Supports integer, fractional, and scientific (`e`/`E`) notation.
    pub fn parse_html(raw: &str) -> Result<Self, DecimalError> {
        let s = strip_leading_trailing_ascii_whitespace(raw);
        if s.is_empty() {
            return Err(DecimalError::Empty);
        }
        let bytes = s.as_bytes();
        let mut i = 0usize;
        let negative = if bytes[i] == b'-' {
            i += 1;
            true
        } else if bytes[i] == b'+' {
            return Err(DecimalError::InvalidSyntax);
        } else {
            false
        };

        let mut digits = String::with_capacity(s.len());
        let mut int_digits = 0usize;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits.push(bytes[i] as char);
            int_digits += 1;
            i += 1;
        }
        let mut frac_digits = 0u32;
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            let frac_start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                digits.push(bytes[i] as char);
                frac_digits += 1;
                i += 1;
            }
            if i == frac_start {
                return Err(DecimalError::InvalidSyntax);
            }
        }
        if int_digits == 0 && frac_digits == 0 {
            return Err(DecimalError::InvalidSyntax);
        }

        let mut exp: i32 = 0;
        if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
            i += 1;
            if i >= bytes.len() {
                return Err(DecimalError::InvalidSyntax);
            }
            let exp_neg = if bytes[i] == b'-' {
                i += 1;
                true
            } else if bytes[i] == b'+' {
                i += 1;
                false
            } else {
                false
            };
            let exp_start = i;
            let mut exp_abs: i32 = 0;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                let d = (bytes[i] - b'0') as i32;
                exp_abs = exp_abs
                    .checked_mul(10)
                    .and_then(|v| v.checked_add(d))
                    .ok_or(DecimalError::Overflow)?;
                i += 1;
            }
            if i == exp_start {
                return Err(DecimalError::InvalidSyntax);
            }
            exp = if exp_neg { -exp_abs } else { exp_abs };
        }
        if i != bytes.len() {
            return Err(DecimalError::InvalidSyntax);
        }

        let trimmed_digits = digits.trim_start_matches('0');
        if trimmed_digits.is_empty() {
            return Ok(Self::ZERO);
        }

        // Trim trailing zeros to maximize headroom inside i128.
        let trailing_zeros = trimmed_digits
            .bytes()
            .rev()
            .take_while(|&b| b == b'0')
            .count();
        let significant = &trimmed_digits[..trimmed_digits.len() - trailing_zeros];
        if significant.len() > 38 {
            return Err(DecimalError::Overflow);
        }

        let mut mantissa = significant
            .parse::<i128>()
            .map_err(|_| DecimalError::Overflow)?;
        if negative {
            mantissa = -mantissa;
        }

        // Value = significant * 10^(trailing_zeros - frac_digits + exp)
        let net_pow10 = (trailing_zeros as i32) - (frac_digits as i32) + exp;
        if net_pow10 >= 0 {
            let mul = pow10_i128(net_pow10 as u32).ok_or(DecimalError::Overflow)?;
            let scaled = mantissa.checked_mul(mul).ok_or(DecimalError::Overflow)?;
            Ok(Self::new(scaled, 0))
        } else {
            let scale = (-net_pow10) as u32;
            Ok(Self::new(mantissa, scale))
        }
    }

    fn normalize(&mut self) {
        if self.mantissa == 0 {
            self.scale = 0;
            return;
        }
        while self.scale > 0 && self.mantissa % 10 == 0 {
            self.mantissa /= 10;
            self.scale -= 1;
        }
    }

    /// Returns `true` if `self == 0`.
    #[inline]
    pub fn is_zero(self) -> bool {
        self.mantissa == 0
    }

    /// Returns `true` if `self > 0`.
    #[inline]
    pub fn is_positive(self) -> bool {
        self.mantissa > 0
    }

    /// Returns `true` if `self < 0`.
    #[inline]
    pub fn is_negative(self) -> bool {
        self.mantissa < 0
    }

    /// Returns `-self`.
    pub fn checked_neg(self) -> Option<Self> {
        self.mantissa
            .checked_neg()
            .map(|m| Self::new(m, self.scale))
    }

    /// Aligns two `ExactDecimal`s to a common `scale = max(self.scale, other.scale)`.
    fn align(self, other: Self) -> Option<(i128, i128, u32)> {
        if self.scale == other.scale {
            return Some((self.mantissa, other.mantissa, self.scale));
        }
        if self.scale < other.scale {
            let diff = other.scale - self.scale;
            let factor = pow10_i128(diff)?;
            let a = self.mantissa.checked_mul(factor)?;
            Some((a, other.mantissa, other.scale))
        } else {
            let diff = self.scale - other.scale;
            let factor = pow10_i128(diff)?;
            let b = other.mantissa.checked_mul(factor)?;
            Some((self.mantissa, b, self.scale))
        }
    }

    /// Exact addition.
    pub fn checked_add(self, other: Self) -> Option<Self> {
        let (a, b, scale) = self.align(other)?;
        Some(Self::new(a.checked_add(b)?, scale))
    }

    /// Exact subtraction.
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        let (a, b, scale) = self.align(other)?;
        Some(Self::new(a.checked_sub(b)?, scale))
    }

    /// Exact multiplication.
    pub fn checked_mul(self, other: Self) -> Option<Self> {
        let mantissa = self.mantissa.checked_mul(other.mantissa)?;
        let scale = self.scale.checked_add(other.scale)?;
        Some(Self::new(mantissa, scale))
    }

    /// Exact Euclidean floor division `(quotient_int, remainder)` such that
    /// `self == quotient_int * divisor + remainder` with `0 <= remainder < |divisor|`
    /// when `divisor > 0`.
    pub fn div_rem_floor(self, divisor: Self) -> Result<(i128, Self), DecimalError> {
        if divisor.is_zero() {
            return Err(DecimalError::DivisionByZero);
        }
        let (a, b, scale) = self.align(divisor).ok_or(DecimalError::Overflow)?;
        let q = a.div_euclid(b);
        let r = a.rem_euclid(b);
        Ok((q, Self::new(r, scale)))
    }

    /// Returns `true` if `(self - base)` is an exact integer multiple of `step`.
    pub fn is_step_aligned(self, base: Self, step: Self) -> Result<bool, DecimalError> {
        if step.is_zero() || step.is_negative() {
            return Err(DecimalError::DivisionByZero);
        }
        let diff = self.checked_sub(base).ok_or(DecimalError::Overflow)?;
        let (_, rem) = diff.div_rem_floor(step)?;
        Ok(rem.is_zero())
    }

    /// Returns the two nearest valid stepped values `(below_or_eq, above_or_eq)` around `self`.
    pub fn nearest_step_pair(self, base: Self, step: Self) -> Result<(Self, Self), DecimalError> {
        if step.is_zero() || step.is_negative() {
            return Err(DecimalError::DivisionByZero);
        }
        let diff = self.checked_sub(base).ok_or(DecimalError::Overflow)?;
        let (q, rem) = diff.div_rem_floor(step)?;
        let low_off = step.checked_mul(Self::from_i128(q)).ok_or(DecimalError::Overflow)?;
        let low = base.checked_add(low_off).ok_or(DecimalError::Overflow)?;
        if rem.is_zero() {
            return Ok((low, low));
        }
        let high = low.checked_add(step).ok_or(DecimalError::Overflow)?;
        Ok((low, high))
    }

    /// Converts to `f64` for fallback comparison or range formatting.
    pub fn to_f64(self) -> f64 {
        if self.mantissa == 0 {
            return 0.0;
        }
        (self.mantissa as f64) / 10f64.powi(self.scale as i32)
    }

    /// Formats as a clean canonical decimal string without unnecessary trailing zeros.
    pub fn to_canonical_string(self) -> String {
        if self.mantissa == 0 {
            return "0".to_string();
        }
        let neg = self.mantissa < 0;
        let abs = self.mantissa.unsigned_abs().to_string();
        let mut out = String::new();
        if neg {
            out.push('-');
        }
        let scale = self.scale as usize;
        if scale == 0 {
            out.push_str(&abs);
        } else if abs.len() <= scale {
            out.push_str("0.");
            for _ in 0..(scale - abs.len()) {
                out.push('0');
            }
            out.push_str(&abs);
        } else {
            let split = abs.len() - scale;
            out.push_str(&abs[..split]);
            out.push('.');
            out.push_str(&abs[split..]);
        }
        out
    }
}

impl Ord for ExactDecimal {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        if let Some((a, b, _)) = self.align(*other) {
            a.cmp(&b)
        } else {
            self.to_f64()
                .partial_cmp(&other.to_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        }
    }
}

impl PartialOrd for ExactDecimal {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for ExactDecimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_string())
    }
}

fn pow10_i128(exp: u32) -> Option<i128> {
    10i128.checked_pow(exp)
}

/// Direction for `stepUp(n)` / `stepDown(n)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepDirection {
    Up,
    Down,
}

/// Errors raised by `stepUp(n)` / `stepDown(n)` per WHATWG HTML §4.10.5.4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError {
    InvalidStateError(String),
    Overflow,
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidStateError(m) => write!(f, "InvalidStateError: {m}"),
            Self::Overflow => write!(f, "Step calculation overflow"),
        }
    }
}

impl std::error::Error for StepError {}

// ============================================================================
// Section 5: Date, Month, Week, Time, Datetime-Local, Color & Number/Range
// ============================================================================

/// HTML `<input type="date">` value (`YYYY-MM-DD`, year >= 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HtmlDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl HtmlDate {
    /// Creates and validates an `HtmlDate`.
    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        if year < 1 || !(1..=12).contains(&month) {
            return None;
        }
        let max_day = days_in_month(year, month);
        if !(1..=max_day).contains(&day) {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// Days since Unix epoch `1970-01-01` (exact proleptic Gregorian calendar).
    pub fn to_epoch_days(self) -> i64 {
        ymd_to_epoch_days(self.year, self.month, self.day)
    }

    /// Reconstructs an `HtmlDate` from days since `1970-01-01`.
    pub fn from_epoch_days(days: i64) -> Option<Self> {
        let (y, m, d) = epoch_days_to_ymd(days);
        Self::new(y, m, d)
    }

    /// Formats as canonical `YYYY-MM-DD` (padding year to at least 4 digits).
    pub fn to_canonical_string(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl fmt::Display for HtmlDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_string())
    }
}

/// HTML `<input type="month">` value (`YYYY-MM`, year >= 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HtmlMonth {
    pub year: i32,
    pub month: u8,
}

impl HtmlMonth {
    /// Creates and validates an `HtmlMonth`.
    pub fn new(year: i32, month: u8) -> Option<Self> {
        if year < 1 || !(1..=12).contains(&month) {
            return None;
        }
        Some(Self { year, month })
    }

    /// Months since `1970-01` (`(year - 1970) * 12 + (month - 1)`).
    pub fn to_epoch_months(self) -> i64 {
        (self.year as i64 - 1970) * 12 + (self.month as i64 - 1)
    }

    /// Reconstructs an `HtmlMonth` from months since `1970-01`.
    pub fn from_epoch_months(months: i64) -> Option<Self> {
        let abs_month = 1970i64 * 12 + months;
        if abs_month < 12 {
            return None;
        }
        let year = (abs_month.div_euclid(12)) as i32;
        let month = (abs_month.rem_euclid(12) + 1) as u8;
        Self::new(year, month)
    }

    /// Formats as canonical `YYYY-MM`.
    pub fn to_canonical_string(self) -> String {
        format!("{:04}-{:02}", self.year, self.month)
    }
}

impl fmt::Display for HtmlMonth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_string())
    }
}

/// HTML `<input type="week">` value (`YYYY-Www`, ISO 8601 week numbering).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HtmlWeek {
    pub year: i32,
    pub week: u8,
}

impl HtmlWeek {
    /// Creates and validates an ISO week (`1..=weeks_in_iso_year(year)`).
    pub fn new(year: i32, week: u8) -> Option<Self> {
        if year < 1 || week < 1 || week > weeks_in_iso_year(year) {
            return None;
        }
        Some(Self { year, week })
    }

    /// Returns the Monday `HtmlDate` of this ISO week.
    pub fn monday_date(self) -> Option<HtmlDate> {
        let jan4_days = ymd_to_epoch_days(self.year, 1, 4);
        let jan4_dow = iso_weekday_from_epoch_days(jan4_days); // 1=Mon..7=Sun
        let week1_monday = jan4_days - (jan4_dow as i64 - 1);
        HtmlDate::from_epoch_days(week1_monday + (self.week as i64 - 1) * 7)
    }

    /// Returns integer weeks since `1970-W01` (`1969-12-29` Monday).
    pub fn to_epoch_weeks(self) -> i64 {
        let w1_1970 = ymd_to_epoch_days(1969, 12, 29);
        let monday = self.monday_date().map(HtmlDate::to_epoch_days).unwrap_or(w1_1970);
        (monday - w1_1970).div_euclid(7)
    }

    /// Reconstructs an `HtmlWeek` from integer weeks since `1970-W01`.
    pub fn from_epoch_weeks(weeks: i64) -> Option<Self> {
        let w1_1970 = ymd_to_epoch_days(1969, 12, 29);
        let monday = HtmlDate::from_epoch_days(w1_1970 + weeks * 7)?;
        iso_week_from_date(monday)
    }

    /// Formats as canonical `YYYY-Www`.
    pub fn to_canonical_string(self) -> String {
        format!("{:04}-W{:02}", self.year, self.week)
    }
}

impl fmt::Display for HtmlWeek {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_string())
    }
}

/// HTML `<input type="time">` value (`00:00:00.000`..=`23:59:59.999`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HtmlTime {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub millisecond: u16,
}

impl HtmlTime {
    /// Creates and validates an `HtmlTime`.
    pub fn new(hour: u8, minute: u8, second: u8, millisecond: u16) -> Option<Self> {
        if hour > 23 || minute > 59 || second > 59 || millisecond > 999 {
            return None;
        }
        Some(Self {
            hour,
            minute,
            second,
            millisecond,
        })
    }

    /// Converts to milliseconds since midnight (`0..86_400_000`).
    pub fn to_millis_of_day(self) -> i64 {
        (self.hour as i64) * 3_600_000
            + (self.minute as i64) * 60_000
            + (self.second as i64) * 1_000
            + (self.millisecond as i64)
    }

    /// Reconstructs `HtmlTime` from milliseconds since midnight (`0..86_400_000`).
    pub fn from_millis_of_day(ms: i64) -> Option<Self> {
        if !(0..86_400_000).contains(&ms) {
            return None;
        }
        let hour = (ms / 3_600_000) as u8;
        let rem1 = ms % 3_600_000;
        let minute = (rem1 / 60_000) as u8;
        let rem2 = rem1 % 60_000;
        let second = (rem2 / 1_000) as u8;
        let millisecond = (rem2 % 1_000) as u16;
        Self::new(hour, minute, second, millisecond)
    }

    /// Formats canonically per WHATWG HTML §2.4.5.6:
    /// - `HH:MM` when `second == 0 && millisecond == 0`
    /// - `HH:MM:SS` when `millisecond == 0`
    /// - `HH:MM:SS.f..fff` trimming trailing fractional zeros.
    pub fn to_canonical_string(self) -> String {
        if self.second == 0 && self.millisecond == 0 {
            format!("{:02}:{:02}", self.hour, self.minute)
        } else if self.millisecond == 0 {
            format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
        } else {
            let ms_str = format!("{:03}", self.millisecond);
            let trimmed = ms_str.trim_end_matches('0');
            format!(
                "{:02}:{:02}:{:02}.{}",
                self.hour, self.minute, self.second, trimmed
            )
        }
    }
}

impl fmt::Display for HtmlTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_string())
    }
}

/// HTML `<input type="datetime-local">` value (`YYYY-MM-DDTHH:MM[:SS[.sss]]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HtmlDateTimeLocal {
    pub date: HtmlDate,
    pub time: HtmlTime,
}

impl HtmlDateTimeLocal {
    /// Converts to milliseconds since `1970-01-01T00:00:00.000`.
    pub fn to_epoch_millis(self) -> i128 {
        (self.date.to_epoch_days() as i128) * 86_400_000 + (self.time.to_millis_of_day() as i128)
    }

    /// Reconstructs from milliseconds since `1970-01-01T00:00:00.000`.
    pub fn from_epoch_millis(ms: i128) -> Option<Self> {
        let days = ms.div_euclid(86_400_000) as i64;
        let tod = ms.rem_euclid(86_400_000) as i64;
        let date = HtmlDate::from_epoch_days(days)?;
        let time = HtmlTime::from_millis_of_day(tod)?;
        Some(Self { date, time })
    }

    /// Formats canonically as `YYYY-MM-DDTHH:MM[:SS[.sss]]`.
    pub fn to_canonical_string(self) -> String {
        format!(
            "{}T{}",
            self.date.to_canonical_string(),
            self.time.to_canonical_string()
        )
    }
}

impl fmt::Display for HtmlDateTimeLocal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_string())
    }
}

/// HTML `<input type="color">` simple color (`#rrggbb`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HtmlColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl HtmlColor {
    /// Creates an `HtmlColor` from RGB components.
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Formats as lowercase `#rrggbb` per WHATWG HTML §2.4.6.
    pub fn to_hex_string(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }
}

impl fmt::Display for HtmlColor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex_string())
    }
}

/// Returns `true` if `year` is a leap year in the proleptic Gregorian calendar.
#[inline]
pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Returns the number of days in `(year, month)` (`month` in `1..=12`).
pub fn days_in_month(year: i32, month: u8) -> u8 {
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

/// Howard Hinnant's exact civil-to-days algorithm relative to `1970-01-01`.
pub fn ymd_to_epoch_days(year: i32, month: u8, day: u8) -> i64 {
    let y = (year as i64) - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = month as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + (day as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's exact days-to-civil algorithm relative to `1970-01-01`.
pub fn epoch_days_to_ymd(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let final_y = y + if m <= 2 { 1 } else { 0 };
    (final_y as i32, m as u8, d as u8)
}

/// Returns ISO weekday (`1 = Monday` .. `7 = Sunday`) from epoch days (`1970-01-01` was Thursday = `4`).
#[inline]
pub fn iso_weekday_from_epoch_days(days: i64) -> u8 {
    ((days + 3).rem_euclid(7) + 1) as u8
}

/// Returns the number of ISO weeks (`52` or `53`) in `year`.
pub fn weeks_in_iso_year(year: i32) -> u8 {
    let jan1_dow = iso_weekday_from_epoch_days(ymd_to_epoch_days(year, 1, 1));
    if jan1_dow == 4 || (jan1_dow == 3 && is_leap_year(year)) {
        53
    } else {
        52
    }
}

/// Computes the ISO 8601 week `(year, week)` containing `date`.
pub fn iso_week_from_date(date: HtmlDate) -> Option<HtmlWeek> {
    let days = date.to_epoch_days();
    let dow = iso_weekday_from_epoch_days(days);
    // Thursday of this ISO week determines the ISO week-year.
    let thursday_days = days + (4 - dow as i64);
    let (iso_year, _, _) = epoch_days_to_ymd(thursday_days);
    let jan1_iso_days = ymd_to_epoch_days(iso_year, 1, 1);
    let doy0 = thursday_days - jan1_iso_days;
    let week = (doy0 / 7 + 1) as u8;
    HtmlWeek::new(iso_year, week)
}

/// State machine & parser for `<input>` `date`, `month`, `week`, `time`, `datetime-local`,
/// `number`, `range`, and `color` values, bounds, and stepping (WHATWG HTML §2.4.5, §2.4.6, §4.10.5).
#[derive(Debug, Clone, Copy, Default)]
pub struct DateTimeColorParser;

impl DateTimeColorParser {
    /// Parses a valid date string `YYYY-MM-DD` (4+ digit year >= 1).
    pub fn parse_date(raw: &str) -> Option<HtmlDate> {
        let parts: Vec<&str> = raw.split('-').collect();
        if parts.len() != 3 || parts[0].len() < 4 || parts[1].len() != 2 || parts[2].len() != 2 {
            return None;
        }
        if !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        let year: i32 = parts[0].parse().ok()?;
        let month: u8 = parts[1].parse().ok()?;
        let day: u8 = parts[2].parse().ok()?;
        HtmlDate::new(year, month, day)
    }

    /// Parses a valid month string `YYYY-MM` (4+ digit year >= 1).
    pub fn parse_month(raw: &str) -> Option<HtmlMonth> {
        let (y_str, m_str) = raw.split_once('-')?;
        if y_str.len() < 4 || m_str.len() != 2 {
            return None;
        }
        if !y_str.bytes().all(|b| b.is_ascii_digit()) || !m_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let year: i32 = y_str.parse().ok()?;
        let month: u8 = m_str.parse().ok()?;
        HtmlMonth::new(year, month)
    }

    /// Parses a valid week string `YYYY-Www` (case-sensitive uppercase `W` per WHATWG HTML §2.4.5.8).
    pub fn parse_week(raw: &str) -> Option<HtmlWeek> {
        let (y_str, w_str) = raw.split_once("-W")?;
        if y_str.len() < 4 || w_str.len() != 2 {
            return None;
        }
        if !y_str.bytes().all(|b| b.is_ascii_digit()) || !w_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let year: i32 = y_str.parse().ok()?;
        let week: u8 = w_str.parse().ok()?;
        HtmlWeek::new(year, week)
    }

    /// Parses a valid time string `HH:MM`, `HH:MM:SS`, or `HH:MM:SS.s[ss]`.
    pub fn parse_time(raw: &str) -> Option<HtmlTime> {
        let (hm_part, frac_part) = match raw.split_once('.') {
            Some((left, right)) => (left, Some(right)),
            None => (raw, None),
        };
        let segs: Vec<&str> = hm_part.split(':').collect();
        if !(segs.len() == 2 || segs.len() == 3) {
            return None;
        }
        if frac_part.is_some() && segs.len() != 3 {
            return None;
        }
        if !segs.iter().all(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        let hour: u8 = segs[0].parse().ok()?;
        let minute: u8 = segs[1].parse().ok()?;
        let second: u8 = if segs.len() == 3 {
            segs[2].parse().ok()?
        } else {
            0
        };
        let millisecond: u16 = match frac_part {
            None => 0,
            Some(f) => {
                if f.is_empty() || f.len() > 3 || !f.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let mut padded = [b'0'; 3];
                for (idx, &b) in f.as_bytes().iter().enumerate() {
                    padded[idx] = b;
                }
                std::str::from_utf8(&padded).ok()?.parse().ok()?
            }
        };
        HtmlTime::new(hour, minute, second, millisecond)
    }

    /// Parses a valid local date and time string (`YYYY-MM-DDTHH:MM[:SS[.sss]]` or space separator).
    pub fn parse_datetime_local(raw: &str) -> Option<HtmlDateTimeLocal> {
        let sep_idx = raw.find(['T', 't', ' '])?;
        let date_part = &raw[..sep_idx];
        let time_part = &raw[sep_idx + 1..];
        let date = Self::parse_date(date_part)?;
        let time = Self::parse_time(time_part)?;
        Some(HtmlDateTimeLocal { date, time })
    }

    /// Parses a WHATWG simple color (`#rrggbb` / `#RRGGBB`, exact 7 ASCII bytes).
    pub fn parse_simple_color(raw: &str) -> Option<HtmlColor> {
        let bytes = raw.as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' {
            return None;
        }
        if !bytes[1..].iter().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let r = u8::from_str_radix(&raw[1..3], 16).ok()?;
        let g = u8::from_str_radix(&raw[3..5], 16).ok()?;
        let b = u8::from_str_radix(&raw[5..7], 16).ok()?;
        Some(HtmlColor::new(r, g, b))
    }

    /// Normalizes a WHATWG simple color to lowercase `#rrggbb` or returns `"#000000"` if invalid.
    pub fn normalize_color_or_default(raw: &str) -> String {
        Self::parse_simple_color(raw)
            .map(HtmlColor::to_hex_string)
            .unwrap_or_else(|| "#000000".to_string())
    }

    /// Converts an input value of the given `InputType` into an `ExactDecimal` in spec
    /// internal units (days for `date`, months for `month`, weeks for `week`, ms for `time`
    /// and `datetime-local`, numeric value for `number`/`range`).
    pub fn value_to_decimal(input_type: InputType, raw: &str) -> Option<ExactDecimal> {
        match input_type {
            InputType::Number | InputType::Range => ExactDecimal::parse_html(raw).ok(),
            InputType::Date => Self::parse_date(raw)
                .map(|d| ExactDecimal::from_i128(d.to_epoch_days() as i128 * 86_400_000)),
            InputType::Month => {
                Self::parse_month(raw).map(|m| ExactDecimal::from_i128(m.to_epoch_months() as i128))
            }
            InputType::Week => Self::parse_week(raw)
                .map(|w| ExactDecimal::from_i128(w.to_epoch_weeks() as i128 * 604_800_000)),
            InputType::Time => {
                Self::parse_time(raw).map(|t| ExactDecimal::from_i128(t.to_millis_of_day() as i128))
            }
            InputType::DatetimeLocal => Self::parse_datetime_local(raw)
                .map(|dt| ExactDecimal::from_i128(dt.to_epoch_millis())),
            _ => None,
        }
    }

    /// Formats an internal unit `ExactDecimal` back into a canonical string for `input_type`.
    pub fn decimal_to_value(input_type: InputType, val: ExactDecimal) -> Option<String> {
        match input_type {
            InputType::Number | InputType::Range => Some(val.to_canonical_string()),
            InputType::Date => {
                let (days, _) = val.div_rem_floor(ExactDecimal::from_i64(86_400_000)).ok()?;
                HtmlDate::from_epoch_days(days as i64).map(HtmlDate::to_canonical_string)
            }
            InputType::Month => {
                let (months, _) = val.div_rem_floor(ExactDecimal::ONE).ok()?;
                HtmlMonth::from_epoch_months(months as i64).map(HtmlMonth::to_canonical_string)
            }
            InputType::Week => {
                let (weeks, _) = val
                    .div_rem_floor(ExactDecimal::from_i64(604_800_000))
                    .ok()?;
                HtmlWeek::from_epoch_weeks(weeks as i64).map(HtmlWeek::to_canonical_string)
            }
            InputType::Time => {
                let (ms, _) = val.div_rem_floor(ExactDecimal::ONE).ok()?;
                HtmlTime::from_millis_of_day(ms as i64).map(HtmlTime::to_canonical_string)
            }
            InputType::DatetimeLocal => {
                let (ms, _) = val.div_rem_floor(ExactDecimal::ONE).ok()?;
                HtmlDateTimeLocal::from_epoch_millis(ms).map(HtmlDateTimeLocal::to_canonical_string)
            }
            _ => None,
        }
    }

    /// Resolves the WHATWG allowed value step in internal units (`None` means `step="any"`).
    pub fn resolve_allowed_step(
        input_type: InputType,
        step_attr: Option<&str>,
    ) -> Option<ExactDecimal> {
        if !input_type.supports_step() {
            return None;
        }
        let scale = ExactDecimal::from_i64(input_type.step_scale_factor_ms());
        let default_step_str = input_type.default_step()?;
        let default_raw = ExactDecimal::parse_html(default_step_str).ok()?;
        let default_scaled = default_raw.checked_mul(scale)?;

        let Some(raw_attr) = step_attr else {
            return Some(default_scaled);
        };
        let trimmed = strip_leading_trailing_ascii_whitespace(raw_attr);
        if trimmed.eq_ignore_ascii_case("any") {
            return None;
        }
        match ExactDecimal::parse_html(trimmed) {
            Ok(parsed) if parsed.is_positive() => {
                let mut scaled = parsed.checked_mul(scale)?;
                // Per WHATWG HTML §4.10.5.3.10, for date/month/week, steps must be integer
                // multiples of 1 unit (fractional steps are rounded or floored to integer >= 1).
                match input_type {
                    InputType::Date => {
                        let day_ms = ExactDecimal::from_i64(86_400_000);
                        let (q, rem) = scaled.div_rem_floor(day_ms).ok()?;
                        if !rem.is_zero() {
                            let rounded = (q + if rem >= ExactDecimal::from_i64(43_200_000) { 1 } else { 0 }).max(1);
                            scaled = ExactDecimal::from_i128(rounded).checked_mul(day_ms)?;
                        }
                    }
                    InputType::Month => {
                        let (q, rem) = scaled.div_rem_floor(ExactDecimal::ONE).ok()?;
                        if !rem.is_zero() {
                            let rounded = (q + if rem >= ExactDecimal::new(5, 1) { 1 } else { 0 }).max(1);
                            scaled = ExactDecimal::from_i128(rounded);
                        }
                    }
                    InputType::Week => {
                        let week_ms = ExactDecimal::from_i64(604_800_000);
                        let (q, rem) = scaled.div_rem_floor(week_ms).ok()?;
                        if !rem.is_zero() {
                            let rounded = (q + if rem >= ExactDecimal::from_i64(302_400_000) { 1 } else { 0 }).max(1);
                            scaled = ExactDecimal::from_i128(rounded).checked_mul(week_ms)?;
                        }
                    }
                    _ => {}
                }
                Some(scaled)
            }
            _ => Some(default_scaled),
        }
    }

    /// Computes the WHATWG step base for `input_type` (`min`, else `value` default, else `0` / epoch).
    pub fn resolve_step_base(
        input_type: InputType,
        min_attr: Option<&str>,
        default_value_attr: Option<&str>,
    ) -> ExactDecimal {
        if let Some(min_s) = min_attr
            && let Some(d) = Self::value_to_decimal(input_type, min_s)
        {
            return d;
        }
        if let Some(def_s) = default_value_attr
            && let Some(d) = Self::value_to_decimal(input_type, def_s)
        {
            return d;
        }
        if input_type == InputType::Week {
            // 1970-W01 is -259_200_000 ms relative to 1970-01-01, or 0 in our epoch-week frame.
            return ExactDecimal::ZERO;
        }
        ExactDecimal::ZERO
    }

    /// Sanitizes `<input type="range">` value per WHATWG HTML §4.10.5.1.11:
    /// clamps between `min` (default `0`) and `max` (default `100`), aligns to `step`, and
    /// falls back to the midpoint `min + (max - min) / 2` (or `min` if `max < min`).
    pub fn sanitize_range_value(
        raw: &str,
        min_attr: Option<&str>,
        max_attr: Option<&str>,
        step_attr: Option<&str>,
    ) -> String {
        let min_d = min_attr
            .and_then(|m| ExactDecimal::parse_html(m).ok())
            .unwrap_or(ExactDecimal::ZERO);
        let max_d = max_attr
            .and_then(|m| ExactDecimal::parse_html(m).ok())
            .filter(|&m| m >= min_d)
            .unwrap_or_else(|| {
                if min_d <= ExactDecimal::from_i64(100) {
                    ExactDecimal::from_i64(100)
                } else {
                    min_d
                }
            });

        let mut val = ExactDecimal::parse_html(raw).unwrap_or_else(|_| {
            // Midpoint: min + (max - min) / 2
            let span = max_d.checked_sub(min_d).unwrap_or(ExactDecimal::ZERO);
            let half = span.checked_mul(ExactDecimal::new(5, 1)).unwrap_or(ExactDecimal::ZERO);
            min_d.checked_add(half).unwrap_or(min_d)
        });

        if val < min_d {
            val = min_d;
        }
        if val > max_d {
            val = max_d;
        }

        if let Some(step) = Self::resolve_allowed_step(InputType::Range, step_attr)
            && let Ok((low, high)) = val.nearest_step_pair(min_d, step)
        {
            if high <= max_d {
                let dist_low = val.checked_sub(low).unwrap_or(ExactDecimal::ZERO);
                let dist_high = high.checked_sub(val).unwrap_or(ExactDecimal::ZERO);
                val = if dist_high <= dist_low { high } else { low };
            } else {
                val = low.max(min_d);
            }
        }
        val.to_canonical_string()
    }
}

// ============================================================================
// Section 6: InputConstraintSpec, UserInteractedTracker & FormValidator
// ============================================================================

/// Complete constraint specification and current state of a single HTML form control.
#[derive(Debug, Clone)]
pub struct InputConstraintSpec {
    pub node_id: Option<NodeId>,
    pub kind: ControlKind,
    pub name: String,
    pub value: String,
    pub default_value: String,
    pub dirty_value: bool,
    pub checked: bool,
    pub default_checked: bool,
    pub indeterminate: bool,
    pub required: bool,
    pub disabled: bool,
    pub disabled_by_fieldset: bool,
    pub readonly: bool,
    pub inside_datalist: bool,
    pub multiple: bool,
    pub has_placeholder: bool,
    pub pattern: Option<String>,
    pub title: Option<String>,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub min: Option<String>,
    pub max: Option<String>,
    pub step: Option<String>,
    pub bad_input: bool,
    pub custom_error: Option<String>,
    pub select_has_value: bool,
    pub file_count: usize,
    pub custom_validity: Option<(ValidityState, String)>,
}

impl InputConstraintSpec {
    /// Creates a new specification for an `<input type="...">`.
    pub fn input(input_type: InputType) -> Self {
        Self {
            node_id: None,
            kind: ControlKind::Input(input_type),
            name: String::new(),
            value: String::new(),
            default_value: String::new(),
            dirty_value: false,
            checked: false,
            default_checked: false,
            indeterminate: false,
            required: false,
            disabled: false,
            disabled_by_fieldset: false,
            readonly: false,
            inside_datalist: false,
            multiple: false,
            has_placeholder: false,
            pattern: None,
            title: None,
            min_length: None,
            max_length: None,
            min: None,
            max: None,
            step: None,
            bad_input: false,
            custom_error: None,
            select_has_value: false,
            file_count: 0,
            custom_validity: None,
        }
    }

    /// Creates a new specification for a `<textarea>`.
    pub fn textarea() -> Self {
        let mut s = Self::input(InputType::Text);
        s.kind = ControlKind::Textarea;
        s
    }

    /// Creates a new specification for a `<select>`.
    pub fn select() -> Self {
        let mut s = Self::input(InputType::Text);
        s.kind = ControlKind::Select;
        s
    }

    /// Creates a new specification for a form-associated custom element.
    pub fn custom_element() -> Self {
        let mut s = Self::input(InputType::Text);
        s.kind = ControlKind::FormAssociatedCustom;
        s
    }

    /// Sets the `NodeId` associated with this control.
    pub fn with_node_id(mut self, id: NodeId) -> Self {
        self.node_id = Some(id);
        self
    }

    /// Sets the control `name`.
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Sets the runtime `value` and marks `dirty_value = true`.
    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self.dirty_value = true;
        self
    }

    /// Sets the initial parser `value` and `default_value` with `dirty_value = false`.
    pub fn with_initial_value(mut self, value: impl Into<String>) -> Self {
        let v = value.into();
        self.value = v.clone();
        self.default_value = v;
        self.dirty_value = false;
        self
    }

    /// Marks `dirty_value` explicitly.
    pub fn with_dirty(mut self, dirty: bool) -> Self {
        self.dirty_value = dirty;
        self
    }

    /// Sets `checked` (for checkbox / radio).
    pub fn with_checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// Sets `required`.
    pub fn with_required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    /// Sets `disabled`.
    pub fn with_disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Sets `readonly`.
    pub fn with_readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    /// Sets `multiple`.
    pub fn with_multiple(mut self, multiple: bool) -> Self {
        self.multiple = multiple;
        self
    }

    /// Sets `pattern`.
    pub fn with_pattern(mut self, pattern: impl Into<String>) -> Self {
        self.pattern = Some(pattern.into());
        self
    }

    /// Sets `title` (used as pattern hint).
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets `minlength`.
    pub fn with_min_length(mut self, len: usize) -> Self {
        self.min_length = Some(len);
        self
    }

    /// Sets `maxlength`.
    pub fn with_max_length(mut self, len: usize) -> Self {
        self.max_length = Some(len);
        self
    }

    /// Sets `min`.
    pub fn with_min(mut self, min: impl Into<String>) -> Self {
        self.min = Some(min.into());
        self
    }

    /// Sets `max`.
    pub fn with_max(mut self, max: impl Into<String>) -> Self {
        self.max = Some(max.into());
        self
    }

    /// Sets `step`.
    pub fn with_step(mut self, step: impl Into<String>) -> Self {
        self.step = Some(step.into());
        self
    }

    /// Sets `bad_input` (e.g. unparseable partial number/date typed by user).
    pub fn with_bad_input(mut self, bad_input: bool) -> Self {
        self.bad_input = bad_input;
        self
    }

    /// Sets `setCustomValidity(message)`. Empty string clears the custom error.
    pub fn set_custom_validity(&mut self, message: impl Into<String>) {
        let msg = message.into();
        if msg.is_empty() {
            self.custom_error = None;
        } else {
            self.custom_error = Some(msg);
        }
    }

    /// Builder convenience for `set_custom_validity`.
    pub fn with_custom_error(mut self, message: impl Into<String>) -> Self {
        self.set_custom_validity(message);
        self
    }

    /// Sets whether `<select>` currently has a non-placeholder selected option.
    pub fn with_select_has_value(mut self, has_value: bool) -> Self {
        self.select_has_value = has_value;
        self
    }

    /// Sets number of selected files for `<input type="file">`.
    pub fn with_file_count(mut self, count: usize) -> Self {
        self.file_count = count;
        self
    }

    /// Extracts an `InputConstraintSpec` directly from a DOM node in `DomTree`.
    pub fn from_dom(tree: &DomTree, node_id: NodeId) -> Option<Self> {
        let tag = tree.tag_name(node_id)?;
        let type_attr = tree.get_attribute(node_id, "type");
        let kind = ControlKind::from_element(tag, type_attr, false)?;

        let disabled_attr = tree.get_attribute(node_id, "disabled").is_some();
        let disabled_by_fieldset = is_disabled_by_ancestor_fieldset(tree, node_id);
        let inside_datalist = has_ancestor_tag(tree, node_id, "datalist");
        let readonly = tree.get_attribute(node_id, "readonly").is_some();
        let required = tree.get_attribute(node_id, "required").is_some();
        let multiple = tree.get_attribute(node_id, "multiple").is_some();
        let checked = tree.get_attribute(node_id, "checked").is_some();
        let has_placeholder = tree
            .get_attribute(node_id, "placeholder")
            .is_some_and(|p| !p.is_empty());

        let min_length = tree
            .get_attribute(node_id, "minlength")
            .and_then(|s| strip_leading_trailing_ascii_whitespace(s).parse::<usize>().ok());
        let max_length = tree
            .get_attribute(node_id, "maxlength")
            .and_then(|s| strip_leading_trailing_ascii_whitespace(s).parse::<usize>().ok());

        let raw_val = match kind {
            ControlKind::Textarea => collect_text_content(tree, node_id),
            ControlKind::Select => {
                let state = SelectControlState::from_dom(tree, node_id);
                state.selected_value().unwrap_or_default()
            }
            _ => tree.get_attribute(node_id, "value").unwrap_or("").to_string(),
        };

        let select_has_value = if kind == ControlKind::Select {
            SelectControlState::from_dom(tree, node_id).has_non_placeholder_selection()
        } else {
            false
        };

        Some(Self {
            node_id: Some(node_id),
            kind,
            name: tree.get_attribute(node_id, "name").unwrap_or("").to_string(),
            value: raw_val.clone(),
            default_value: raw_val,
            dirty_value: false,
            checked,
            default_checked: checked,
            indeterminate: false,
            required,
            disabled: disabled_attr,
            disabled_by_fieldset,
            readonly,
            inside_datalist,
            multiple,
            has_placeholder,
            pattern: tree.get_attribute(node_id, "pattern").map(str::to_string),
            title: tree.get_attribute(node_id, "title").map(str::to_string),
            min_length,
            max_length,
            min: tree.get_attribute(node_id, "min").map(str::to_string),
            max: tree.get_attribute(node_id, "max").map(str::to_string),
            step: tree.get_attribute(node_id, "step").map(str::to_string),
            bad_input: false,
            custom_error: None,
            select_has_value,
            file_count: 0,
            custom_validity: None,
        })
    }

    /// Returns `true` if the control is effectively disabled (own `disabled` attribute or
    /// disabled ancestor `<fieldset>` excluding its first `<legend>` child).
    #[inline]
    pub fn is_effectively_disabled(&self) -> bool {
        self.disabled || self.disabled_by_fieldset
    }

    /// Returns `true` if `readonly` bars this control from constraint validation.
    #[inline]
    pub fn is_effectively_readonly(&self) -> bool {
        if !self.readonly {
            return false;
        }
        match self.kind {
            ControlKind::Input(it) => it.supports_readonly(),
            ControlKind::Textarea => true,
            _ => false,
        }
    }

    /// Returns `true` if this control is a candidate for constraint validation (`willValidate`).
    pub fn will_validate(&self) -> bool {
        if !self.kind.is_candidate_for_validation_type() {
            return false;
        }
        if self.is_effectively_disabled() || self.is_effectively_readonly() || self.inside_datalist {
            return false;
        }
        true
    }

    /// Returns the sanitized value used for validation and submission.
    pub fn sanitized_value(&self) -> String {
        match self.kind {
            ControlKind::Input(it) => sanitize_input_value(it, &self.value),
            ControlKind::Textarea => normalize_newlines_lf(&self.value),
            _ => self.value.clone(),
        }
    }

    /// Steps the control value up or down by `n` steps per WHATWG HTML §4.10.5.4 (`stepUp(n)` / `stepDown(n)`).
    pub fn apply_step(&mut self, direction: StepDirection, n: i64) -> Result<String, StepError> {
        let ControlKind::Input(it) = self.kind else {
            return Err(StepError::InvalidStateError(
                "element is not an <input> control".to_string(),
            ));
        };
        if !it.supports_step() {
            return Err(StepError::InvalidStateError(format!(
                "input type '{}' does not support stepUp/stepDown",
                it.as_str()
            )));
        }
        let Some(step) = DateTimeColorParser::resolve_allowed_step(it, self.step.as_deref()) else {
            return Err(StepError::InvalidStateError(
                "cannot step when step=\"any\"".to_string(),
            ));
        };
        if step.is_zero() || step.is_negative() {
            return Err(StepError::InvalidStateError("invalid non-positive step".to_string()));
        }

        let signed_n = match direction {
            StepDirection::Up => n,
            StepDirection::Down => -n,
        };
        if signed_n == 0 {
            return Ok(self.value.clone());
        }

        let step_base = DateTimeColorParser::resolve_step_base(
            it,
            self.min.as_deref(),
            if self.default_value.is_empty() {
                None
            } else {
                Some(self.default_value.as_str())
            },
        );
        let min_bound = self
            .min
            .as_deref()
            .and_then(|s| DateTimeColorParser::value_to_decimal(it, s));
        let max_bound = self
            .max
            .as_deref()
            .and_then(|s| DateTimeColorParser::value_to_decimal(it, s));

        let cur_opt = DateTimeColorParser::value_to_decimal(it, &self.value);
        let next_val = match cur_opt {
            Some(cur) => {
                // Check if current value already matches step alignment.
                let aligned = cur.is_step_aligned(step_base, step).unwrap_or(false);
                if aligned {
                    let delta = step
                        .checked_mul(ExactDecimal::from_i64(signed_n))
                        .ok_or(StepError::Overflow)?;
                    cur.checked_add(delta).ok_or(StepError::Overflow)?
                } else {
                    let (low, high) = cur
                        .nearest_step_pair(step_base, step)
                        .map_err(|_| StepError::Overflow)?;
                    if signed_n > 0 {
                        let extra = step
                            .checked_mul(ExactDecimal::from_i64(signed_n - 1))
                            .ok_or(StepError::Overflow)?;
                        high.checked_add(extra).ok_or(StepError::Overflow)?
                    } else {
                        let extra = step
                            .checked_mul(ExactDecimal::from_i64((-signed_n) - 1))
                            .ok_or(StepError::Overflow)?;
                        low.checked_sub(extra).ok_or(StepError::Overflow)?
                    }
                }
            }
            None => {
                // WHATWG §4.10.5.4: when value is empty or invalid, start from step_base / 0 / min.
                let default_start = if let Some(min_v) = min_bound {
                    min_v
                } else if it == InputType::Range {
                    let max_v = max_bound.unwrap_or(ExactDecimal::from_i64(100));
                    max_v.checked_mul(ExactDecimal::new(5, 1)).unwrap_or(ExactDecimal::ZERO)
                } else {
                    step_base
                };
                if signed_n > 0 {
                    let delta = step
                        .checked_mul(ExactDecimal::from_i64(signed_n - 1))
                        .ok_or(StepError::Overflow)?;
                    default_start.checked_add(delta).ok_or(StepError::Overflow)?
                } else {
                    let delta = step
                        .checked_mul(ExactDecimal::from_i64((-signed_n) - 1))
                        .ok_or(StepError::Overflow)?;
                    default_start.checked_sub(delta).ok_or(StepError::Overflow)?
                }
            }
        };

        // Clamp to min/max while preserving step alignment.
        let mut clamped = next_val;
        if let Some(min_v) = min_bound
            && clamped < min_v
        {
            let (low, high) = min_v
                .nearest_step_pair(step_base, step)
                .map_err(|_| StepError::Overflow)?;
            clamped = if low >= min_v { low } else { high };
        }
        if let Some(max_v) = max_bound
            && clamped > max_v
        {
            let (low, _) = max_v
                .nearest_step_pair(step_base, step)
                .map_err(|_| StepError::Overflow)?;
            clamped = low;
            if let Some(min_v) = min_bound
                && clamped < min_v
            {
                return Err(StepError::InvalidStateError(
                    "no valid stepped value exists between min and max".to_string(),
                ));
            }
        }

        let formatted = DateTimeColorParser::decimal_to_value(it, clamped).ok_or_else(|| {
            StepError::InvalidStateError("stepped value out of representable calendar bounds".into())
        })?;
        self.value = formatted.clone();
        self.dirty_value = true;
        Ok(formatted)
    }

    /// Convenience wrapper for `stepUp(n)`.
    pub fn step_up(&mut self, n: i64) -> Result<String, StepError> {
        if n >= 0 {
            self.apply_step(StepDirection::Up, n)
        } else {
            self.apply_step(StepDirection::Down, -n)
        }
    }

    /// Convenience wrapper for `stepDown(n)`.
    pub fn step_down(&mut self, n: i64) -> Result<String, StepError> {
        if n >= 0 {
            self.apply_step(StepDirection::Down, n)
        } else {
            self.apply_step(StepDirection::Up, -n)
        }
    }
}

/// Checks if `node` is inside a disabled `<fieldset>` while NOT inside that fieldset's
/// first `<legend>` element child (WHATWG HTML §4.10.15).
pub fn is_disabled_by_ancestor_fieldset(tree: &DomTree, node: NodeId) -> bool {
    let mut cur = node;
    let mut prev_child = node;
    while let Some(parent) = tree.parent(cur) {
        if tree.tag_name(parent).is_some_and(|t| t.eq_ignore_ascii_case("fieldset"))
            && tree.get_attribute(parent, "disabled").is_some()
        {
            // Find the first <legend> element child of this <fieldset>.
            let first_legend = tree.children(parent).into_iter().find(|&c| {
                tree.tag_name(c)
                    .is_some_and(|t| t.eq_ignore_ascii_case("legend"))
            });
            // If `prev_child` (the direct child of `<fieldset>` on the path to `node`)
            // is the first `<legend>`, the control is NOT disabled by this fieldset!
            if first_legend != Some(prev_child) {
                return true;
            }
        }
        prev_child = parent;
        cur = parent;
    }
    false
}

/// Returns `true` if `node` has an ancestor with tag `tag_name` (ASCII case-insensitive).
pub fn has_ancestor_tag(tree: &DomTree, node: NodeId, tag_name: &str) -> bool {
    let mut cur = tree.parent(node);
    while let Some(id) = cur {
        if tree
            .tag_name(id)
            .is_some_and(|t| t.eq_ignore_ascii_case(tag_name))
        {
            return true;
        }
        cur = tree.parent(id);
    }
    false
}

/// Collects concatenated descendant `Text` node content of `node` in tree order.
pub fn collect_text_content(tree: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    let mut stack = vec![node];
    while let Some(id) = stack.pop() {
        if let Some(n) = tree.get_node(id)
            && let NodeData::Text(ref t) = n.data
        {
            out.push_str(t);
        }
        let children = tree.children(id);
        for c in children.into_iter().rev() {
            stack.push(c);
        }
    }
    out
}

/// Tracks user interaction state per control `NodeId` for CSS `:user-valid` and `:user-invalid`
/// (Selectors Level 4 §14.3.5 / HTML §4.16).
#[derive(Debug, Clone, Default)]
pub struct UserInteractedTracker {
    interacted: HashSet<NodeId>,
    dirty: HashSet<NodeId>,
}

impl UserInteractedTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks `node` as having been edited by the user (`dirty`).
    pub fn mark_edited(&mut self, node: NodeId) {
        self.dirty.insert(node);
    }

    /// Marks `node` as having lost focus (`blur`) — triggers `:user-valid` / `:user-invalid`
    /// if the control was edited.
    pub fn mark_blurred(&mut self, node: NodeId) {
        if self.dirty.contains(&node) {
            self.interacted.insert(node);
        }
    }

    /// Directly marks `node` as user-interacted (e.g. upon form submission attempt or direct commit).
    pub fn mark_interacted(&mut self, node: NodeId) {
        self.dirty.insert(node);
        self.interacted.insert(node);
    }

    /// Clears user-interacted state on form reset (`<form>.reset()`).
    pub fn reset_control(&mut self, node: NodeId) {
        self.interacted.remove(&node);
        self.dirty.remove(&node);
    }

    /// Clears all tracked user-interaction state.
    pub fn clear(&mut self) {
        self.interacted.clear();
        self.dirty.clear();
    }

    /// Returns `true` if `node` has crossed the user-interacted threshold.
    #[inline]
    pub fn has_interacted(&self, node: NodeId) -> bool {
        self.interacted.contains(&node)
    }
}

/// Result of validating an entire `<form>` (`checkValidity` / `reportValidity`).
#[derive(Debug, Clone)]
pub struct FormValidationResult {
    pub valid: bool,
    pub invalid_controls: Vec<(NodeId, ValidationReport)>,
    pub total_validated: usize,
}

/// HTML5 Constraint Validation Engine (§4.10.19).
#[derive(Debug, Clone, Default)]
pub struct FormValidator {
    pub message_formatter: ValidationMessage,
    pub interacted: UserInteractedTracker,
}

impl FormValidator {
    /// Creates a new `FormValidator` with default English validation messages.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `FormValidator` with custom localized message templates.
    pub fn with_locale(locale: ValidationLocale) -> Self {
        Self {
            message_formatter: ValidationMessage::with_locale(locale),
            interacted: UserInteractedTracker::new(),
        }
    }

    /// Validates a single control given its `InputConstraintSpec` and optional radio group
    /// satisfaction flag (`radio_group_checked` is ignored for non-radio controls).
    pub fn validate_control(
        &self,
        spec: &InputConstraintSpec,
        radio_group_checked: Option<bool>,
    ) -> ValidationReport {
        let mut validity = ValidityState::new();
        let mut ctx = ValidationMessageContext {
            control_kind: Some(spec.kind),
            title_hint: spec.title.clone(),
            min_length: spec.min_length,
            max_length: spec.max_length,
            min_bound: spec.min.clone(),
            max_bound: spec.max.clone(),
            ..Default::default()
        };

        // Always evaluate customError first so ValidityState reflects setCustomValidity even when barred,
        // though `will_validate` controls whether it blocks submission.
        if let Some(ref msg) = spec.custom_error
            && !msg.is_empty()
        {
            validity.custom_error = true;
            ctx.custom_message = msg.clone();
        }

        if let Some((ref custom_flags, ref custom_msg)) = spec.custom_validity {
            validity.merge(custom_flags);
            if custom_flags.has_error() && ctx.custom_message.is_empty() {
                ctx.custom_message = custom_msg.clone();
            }
        }

        let will_validate = spec.will_validate();
        let mut nearest_step_values = None;
        let mut in_range_capable = false;
        let mut range_violation = false;

        if will_validate {
            // `badInput` (e.g. browser/UI could not parse user's text into a number/date)
            if spec.bad_input {
                validity.bad_input = true;
            }

            let sanitized = spec.sanitized_value();
            let char_len = utf16_len(&sanitized);
            ctx.current_utf16_len = char_len;

            // 1. valueMissing
            if spec.required {
                match spec.kind {
                    ControlKind::Input(InputType::Checkbox) => {
                        if !spec.checked {
                            validity.value_missing = true;
                        }
                    }
                    ControlKind::Input(InputType::Radio) => {
                        let satisfied = radio_group_checked.unwrap_or(spec.checked);
                        if !satisfied {
                            validity.value_missing = true;
                        }
                    }
                    ControlKind::Input(InputType::File) => {
                        if spec.file_count == 0 {
                            validity.value_missing = true;
                        }
                    }
                    ControlKind::Select => {
                        if !spec.select_has_value {
                            validity.value_missing = true;
                        }
                    }
                    ControlKind::Input(it) if it.supports_required() => {
                        if sanitized.is_empty() && !spec.bad_input {
                            validity.value_missing = true;
                        }
                    }
                    ControlKind::Textarea if sanitized.is_empty() => {
                        validity.value_missing = true;
                    }
                    _ => {}
                }
            }

            // 2. typeMismatch (email, url)
            if !sanitized.is_empty()
                && let ControlKind::Input(it) = spec.kind
            {
                match it {
                    InputType::Email if !is_valid_whatwg_email_list(&sanitized, spec.multiple) => {
                        validity.type_mismatch = true;
                    }
                    InputType::Url if !is_valid_whatwg_url(&sanitized) => {
                        validity.type_mismatch = true;
                    }
                    _ => {}
                }
            }

            // 3. patternMismatch (ECMAScript `u`-mode anchored ^(?:pattern)$)
            if !sanitized.is_empty()
                && let ControlKind::Input(it) = spec.kind
                && it.supports_pattern()
                && let Some(ref pat) = spec.pattern
                && EcmaRegExp::check_html_pattern(pat, &sanitized)
                    == PatternMatchResult::Mismatched
            {
                validity.pattern_mismatch = true;
            }

            // 4. tooLong / tooShort (UTF-16 code units, dirty value check)
            let supports_len = match spec.kind {
                ControlKind::Input(it) => it.supports_length_constraints(),
                ControlKind::Textarea => true,
                _ => false,
            };
            if supports_len && spec.dirty_value && !sanitized.is_empty() {
                if let Some(max_l) = spec.max_length
                    && char_len > max_l
                {
                    validity.too_long = true;
                }
                if let Some(min_l) = spec.min_length
                    && char_len < min_l
                {
                    validity.too_short = true;
                }
            }

            // 5. rangeUnderflow / rangeOverflow / stepMismatch (ExactDecimal)
            if let ControlKind::Input(it) = spec.kind
                && it.supports_min_max()
            {
                let min_dec = spec
                    .min
                    .as_deref()
                    .and_then(|m| DateTimeColorParser::value_to_decimal(it, m));
                let max_dec = spec
                    .max
                    .as_deref()
                    .and_then(|m| DateTimeColorParser::value_to_decimal(it, m));

                if min_dec.is_some() || max_dec.is_some() {
                    in_range_capable = true;
                }

                if let Some(val_dec) = DateTimeColorParser::value_to_decimal(it, &sanitized) {
                    if let Some(min_v) = min_dec
                        && val_dec < min_v
                    {
                        validity.range_underflow = true;
                        range_violation = true;
                    }
                    if let Some(max_v) = max_dec
                        && val_dec > max_v
                    {
                        validity.range_overflow = true;
                        range_violation = true;
                    }

                    if let Some(step_dec) =
                        DateTimeColorParser::resolve_allowed_step(it, spec.step.as_deref())
                    {
                        let step_base = DateTimeColorParser::resolve_step_base(
                            it,
                            spec.min.as_deref(),
                            if spec.default_value.is_empty() {
                                None
                            } else {
                                Some(spec.default_value.as_str())
                            },
                        );
                        if let Ok(false) = val_dec.is_step_aligned(step_base, step_dec) {
                            validity.step_mismatch = true;
                            if let Ok((low, high)) = val_dec.nearest_step_pair(step_base, step_dec)
                                && let (Some(l_str), Some(h_str)) = (
                                    DateTimeColorParser::decimal_to_value(it, low),
                                    DateTimeColorParser::decimal_to_value(it, high),
                                )
                            {
                                nearest_step_values = Some((l_str, h_str));
                            }
                        }
                    }
                }
            }
        }

        ctx.nearest_steps = nearest_step_values.clone();
        let validation_message = if will_validate {
            self.message_formatter.format(&validity, &ctx)
        } else {
            String::new()
        };

        let is_valid = validity.valid();
        let user_interacted = spec
            .node_id
            .is_some_and(|id| self.interacted.has_interacted(id));
        let disabled = spec.is_effectively_disabled();
        let read_only = !matches!(spec.kind, ControlKind::Input(InputType::Checkbox | InputType::Radio))
            && (spec.readonly || disabled);

        let pseudo_states = ControlPseudoStates {
            valid: will_validate && is_valid,
            invalid: will_validate && !is_valid,
            user_valid: will_validate && user_interacted && is_valid,
            user_invalid: will_validate && user_interacted && !is_valid,
            in_range: will_validate && in_range_capable && !range_violation,
            out_of_range: will_validate && in_range_capable && range_violation,
            required: spec.required,
            optional: !spec.required && spec.kind != ControlKind::Fieldset,
            enabled: !disabled,
            disabled,
            read_only,
            read_write: !read_only && !disabled,
            checked: spec.checked,
            indeterminate: spec.indeterminate,
            placeholder_shown: spec.has_placeholder && spec.value.is_empty(),
            default_state: spec.default_checked,
        };

        ValidationReport {
            will_validate,
            validity,
            validation_message,
            nearest_step_values,
            pseudo_states,
        }
    }

    /// Validates all controls associated with `form_id` in document order, including
    /// external controls linked via `form="<id>"` and form-associated custom elements.
    pub fn validate_form(
        &mut self,
        tree: &DomTree,
        form_id: NodeId,
        custom_internals: &HashMap<NodeId, ElementInternals>,
        mark_interacted_on_report: bool,
    ) -> FormValidationResult {
        let controls = collect_form_associated_controls(tree, form_id, custom_internals);
        let radio_coord = RadioGroupCoordinator::from_dom(tree, Some(form_id));
        let mut invalid_controls = Vec::new();
        let mut total_validated = 0usize;

        for ctrl_id in controls {
            let Some(mut spec) = InputConstraintSpec::from_dom(tree, ctrl_id) else {
                if let Some(internals) = custom_internals.get(&ctrl_id) {
                    let mut cspec = InputConstraintSpec::custom_element().with_node_id(ctrl_id);
                    cspec.disabled = tree.get_attribute(ctrl_id, "disabled").is_some()
                        || is_disabled_by_ancestor_fieldset(tree, ctrl_id);
                    cspec.custom_validity =
                        Some((internals.validity, internals.validation_message.clone()));
                    let rep = self.validate_control(&cspec, None);
                    if rep.will_validate {
                        total_validated += 1;
                        if mark_interacted_on_report {
                            self.interacted.mark_interacted(ctrl_id);
                        }
                        if !rep.check_validity() {
                            invalid_controls.push((ctrl_id, rep));
                        }
                    }
                }
                continue;
            };

            if let Some(internals) = custom_internals.get(&ctrl_id) {
                spec.custom_validity =
                    Some((internals.validity, internals.validation_message.clone()));
            }

            let radio_ok = if spec.kind == ControlKind::Input(InputType::Radio) {
                Some(radio_coord.is_group_checked(Some(form_id), &spec.name))
            } else {
                None
            };

            let report = self.validate_control(&spec, radio_ok);
            if report.will_validate {
                total_validated += 1;
                if mark_interacted_on_report {
                    self.interacted.mark_interacted(ctrl_id);
                }
                if !report.check_validity() {
                    invalid_controls.push((ctrl_id, report));
                }
            }
        }

        FormValidationResult {
            valid: invalid_controls.is_empty(),
            invalid_controls,
            total_validated,
        }
    }
}

/// Collects all form-listed control `NodeId`s associated with `form_id` in tree order
/// (both descendants of `<form>` without an overriding `form="..."` attribute, and
/// outside controls whose `form="..."` attribute matches `form_id`'s `id`).
pub fn collect_form_associated_controls(
    tree: &DomTree,
    form_id: NodeId,
    custom_internals: &HashMap<NodeId, ElementInternals>,
) -> Vec<NodeId> {
    let form_dom_id = tree.get_attribute(form_id, "id").filter(|s| !s.is_empty());
    let mut out = Vec::new();
    let mut stack = vec![tree.root_id()];

    while let Some(id) = stack.pop() {
        if id != form_id && tree.node_type(id) == Some(NodeType::Element) {
            let tag = tree.tag_name(id).unwrap_or("");
            let is_custom_form = custom_internals.contains_key(&id);
            let is_control =
                ControlKind::from_element(tag, tree.get_attribute(id, "type"), is_custom_form)
                    .is_some();

            if is_control {
                let owner = resolve_form_owner(tree, id, form_dom_id, form_id);
                if owner == Some(form_id) {
                    out.push(id);
                }
            }
        }
        let children = tree.children(id);
        for c in children.into_iter().rev() {
            stack.push(c);
        }
    }
    out
}

fn resolve_form_owner(
    tree: &DomTree,
    control: NodeId,
    target_form_dom_id: Option<&str>,
    target_form_node: NodeId,
) -> Option<NodeId> {
    if let Some(form_attr) = tree.get_attribute(control, "form") {
        if target_form_dom_id == Some(form_attr) {
            return Some(target_form_node);
        }
        return None;
    }
    let mut cur = tree.parent(control);
    while let Some(id) = cur {
        if tree
            .tag_name(id)
            .is_some_and(|t| t.eq_ignore_ascii_case("form"))
        {
            return Some(id);
        }
        cur = tree.parent(id);
    }
    None
}

// ============================================================================
// Section 7: Control State Machines (RadioGroup, Datalist, File, Select)
// ============================================================================

/// State of a single radio button tracked by `RadioGroupCoordinator`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioButtonEntry {
    pub node_id: NodeId,
    pub form_owner: Option<NodeId>,
    pub name: String,
    pub value: String,
    pub checked: bool,
    pub default_checked: bool,
    pub required: bool,
    pub disabled: bool,
}

/// Manages mutual exclusion, required-group validity, and keyboard navigation for
/// same-`name` `<input type="radio">` groups (WHATWG HTML §4.10.5.1.13).
#[derive(Debug, Clone, Default)]
pub struct RadioGroupCoordinator {
    buttons: Vec<RadioButtonEntry>,
}

impl RadioGroupCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans `tree` (optionally scoped to `form_filter`) and builds radio button groups.
    pub fn from_dom(tree: &DomTree, form_filter: Option<NodeId>) -> Self {
        let mut buttons = Vec::new();
        let form_dom_id = form_filter.and_then(|fid| tree.get_attribute(fid, "id"));
        let mut stack = vec![tree.root_id()];

        while let Some(id) = stack.pop() {
            if tree.node_type(id) == Some(NodeType::Element)
                && tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("input"))
                && InputType::from_attr(tree.get_attribute(id, "type")) == InputType::Radio
            {
                let owner = find_radio_form_owner(tree, id);
                if let Some(target_form) = form_filter {
                    let attr_match = tree
                        .get_attribute(id, "form")
                        .is_some_and(|f| form_dom_id == Some(f));
                    if owner != Some(target_form) && !attr_match {
                        // Continue traversal, do not add to this form scope.
                        for c in tree.children(id).into_iter().rev() {
                            stack.push(c);
                        }
                        continue;
                    }
                }
                let name = tree.get_attribute(id, "name").unwrap_or("").to_string();
                let value = tree.get_attribute(id, "value").unwrap_or("on").to_string();
                let checked = tree.get_attribute(id, "checked").is_some();
                let required = tree.get_attribute(id, "required").is_some();
                let disabled = tree.get_attribute(id, "disabled").is_some()
                    || is_disabled_by_ancestor_fieldset(tree, id);

                buttons.push(RadioButtonEntry {
                    node_id: id,
                    form_owner: form_filter.or(owner),
                    name,
                    value,
                    checked,
                    default_checked: checked,
                    required,
                    disabled,
                });
            }
            for c in tree.children(id).into_iter().rev() {
                stack.push(c);
            }
        }

        let mut coord = Self { buttons };
        coord.normalize_mutual_exclusion();
        coord
    }

    /// Registers a radio button programmatically. If `checked == true` and `name` is non-empty,
    /// unchecks all existing radios in the same `(form_owner, name)` group.
    pub fn register(&mut self, entry: RadioButtonEntry) {
        let form_owner = entry.form_owner;
        let name = entry.name.clone();
        let checked = entry.checked;
        let node_id = entry.node_id;
        self.buttons.retain(|b| b.node_id != node_id);
        self.buttons.push(entry);
        if checked && !name.is_empty() {
            self.select_radio(node_id);
            let _ = form_owner;
        }
    }

    fn normalize_mutual_exclusion(&mut self) {
        let mut last_checked: HashMap<(Option<NodeId>, String), NodeId> = HashMap::new();
        for btn in &self.buttons {
            if !btn.name.is_empty() && btn.checked {
                last_checked.insert((btn.form_owner, btn.name.clone()), btn.node_id);
            }
        }
        for btn in &mut self.buttons {
            if btn.name.is_empty() {
                continue;
            }
            if let Some(&winner) = last_checked.get(&(btn.form_owner, btn.name.clone())) {
                btn.checked = btn.node_id == winner;
            }
        }
    }

    /// Checks `node_id` and unchecks all other radio buttons in the same `(form_owner, name)` group.
    /// Returns `true` if `node_id` was found.
    pub fn select_radio(&mut self, node_id: NodeId) -> bool {
        let Some((form_owner, name)) = self
            .buttons
            .iter()
            .find(|b| b.node_id == node_id)
            .map(|b| (b.form_owner, b.name.clone()))
        else {
            return false;
        };

        for btn in &mut self.buttons {
            if btn.node_id == node_id {
                btn.checked = true;
            } else if !name.is_empty() && btn.form_owner == form_owner && btn.name == name {
                btn.checked = false;
            }
        }
        true
    }

    /// Returns the currently checked `NodeId` in `(form_owner, name)`.
    pub fn selected_in_group(&self, form_owner: Option<NodeId>, name: &str) -> Option<NodeId> {
        if name.is_empty() {
            return None;
        }
        self.buttons
            .iter()
            .find(|b| b.form_owner == form_owner && b.name == name && b.checked)
            .map(|b| b.node_id)
    }

    /// Returns the selected `(value)` in `(form_owner, name)`.
    pub fn selected_value(&self, form_owner: Option<NodeId>, name: &str) -> Option<&str> {
        if name.is_empty() {
            return None;
        }
        self.buttons
            .iter()
            .find(|b| b.form_owner == form_owner && b.name == name && b.checked)
            .map(|b| b.value.as_str())
    }

    /// Returns `true` if any radio in `(form_owner, name)` is checked.
    pub fn is_group_checked(&self, form_owner: Option<NodeId>, name: &str) -> bool {
        self.selected_in_group(form_owner, name).is_some()
    }

    /// Checks whether the radio group satisfies `required` constraints (WHATWG HTML §4.10.5.1.13):
    /// if any button in the group has `required`, at least one button in the group must be checked.
    pub fn is_group_required_satisfied(&self, form_owner: Option<NodeId>, name: &str) -> bool {
        let any_required = self
            .buttons
            .iter()
            .any(|b| b.form_owner == form_owner && b.name == name && b.required && !b.disabled);
        if !any_required {
            return true;
        }
        self.is_group_checked(form_owner, name)
    }

    /// Moves selection to the next enabled radio in the group (wrapping around, arrow-down/right).
    pub fn step_next(&mut self, current: NodeId) -> Option<NodeId> {
        self.step_direction(current, true)
    }

    /// Moves selection to the previous enabled radio in the group (wrapping around, arrow-up/left).
    pub fn step_prev(&mut self, current: NodeId) -> Option<NodeId> {
        self.step_direction(current, false)
    }

    fn step_direction(&mut self, current: NodeId, forward: bool) -> Option<NodeId> {
        let (owner, name) = self
            .buttons
            .iter()
            .find(|b| b.node_id == current)
            .map(|b| (b.form_owner, b.name.clone()))?;
        if name.is_empty() {
            return None;
        }
        let enabled_ids: Vec<NodeId> = self
            .buttons
            .iter()
            .filter(|b| b.form_owner == owner && b.name == name && !b.disabled)
            .map(|b| b.node_id)
            .collect();
        if enabled_ids.is_empty() {
            return None;
        }
        let pos = enabled_ids.iter().position(|&id| id == current)?;
        let next_pos = if forward {
            (pos + 1) % enabled_ids.len()
        } else {
            (pos + enabled_ids.len() - 1) % enabled_ids.len()
        };
        let target = enabled_ids[next_pos];
        self.select_radio(target);
        Some(target)
    }

    /// Resets all radio buttons back to their `default_checked` state.
    pub fn reset_all(&mut self) {
        for btn in &mut self.buttons {
            btn.checked = btn.default_checked;
        }
        self.normalize_mutual_exclusion();
    }

    /// Returns all tracked radio button entries.
    pub fn entries(&self) -> &[RadioButtonEntry] {
        &self.buttons
    }
}

fn find_radio_form_owner(tree: &DomTree, node: NodeId) -> Option<NodeId> {
    if let Some(attr_id) = tree.get_attribute(node, "form") {
        let mut stack = vec![tree.root_id()];
        while let Some(id) = stack.pop() {
            if tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("form"))
                && tree.get_attribute(id, "id") == Some(attr_id)
            {
                return Some(id);
            }
            for c in tree.children(id).into_iter().rev() {
                stack.push(c);
            }
        }
        return None;
    }
    let mut cur = tree.parent(node);
    while let Some(id) = cur {
        if tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("form")) {
            return Some(id);
        }
        cur = tree.parent(id);
    }
    None
}

/// Option extracted from `<datalist><option ...></datalist>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatalistOption {
    pub value: String,
    pub label: String,
    pub disabled: bool,
}

/// Match quality tier for `<datalist>` filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DatalistMatchKind {
    Exact,
    Prefix,
    WordBoundary,
    Substring,
}

/// Ranked `<datalist>` suggestion returned by `DatalistFilter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatalistMatch {
    pub option: DatalistOption,
    pub match_kind: DatalistMatchKind,
    pub matched_label: bool,
}

/// Extracts and filters `<datalist>` `<option>` suggestions using prefix-prioritized,
/// case-insensitive substring matching (WHATWG HTML §4.10.8).
#[derive(Debug, Clone, Default)]
pub struct DatalistFilter {
    options: Vec<DatalistOption>,
}

impl DatalistFilter {
    /// Creates an empty `DatalistFilter`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `DatalistFilter` from explicit `DatalistOption`s.
    pub fn from_options(options: Vec<DatalistOption>) -> Self {
        Self { options }
    }

    /// Extracts `<option>` children/descendants from a `<datalist>` node in `DomTree`
    /// or looks up `<datalist id="...">` referenced by an `<input list="...">`.
    pub fn from_dom_datalist(tree: &DomTree, datalist_id: NodeId) -> Self {
        let mut options = Vec::new();
        let mut stack = vec![datalist_id];
        while let Some(id) = stack.pop() {
            if tree.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("option")) {
                let disabled = tree.get_attribute(id, "disabled").is_some();
                let text = collect_text_content(tree, id);
                let value = tree
                    .get_attribute(id, "value")
                    .map(str::to_string)
                    .unwrap_or_else(|| text.trim().to_string());
                let label = tree
                    .get_attribute(id, "label")
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        if text.trim().is_empty() {
                            value.clone()
                        } else {
                            text.trim().to_string()
                        }
                    });
                options.push(DatalistOption {
                    value,
                    label,
                    disabled,
                });
                continue;
            }
            for c in tree.children(id).into_iter().rev() {
                stack.push(c);
            }
        }
        Self { options }
    }

    /// Finds `<datalist id="...">` in `tree` by `list` attribute value and builds a `DatalistFilter`.
    pub fn from_dom_by_id(tree: &DomTree, list_attr: &str) -> Option<Self> {
        if list_attr.is_empty() {
            return None;
        }
        let mut stack = vec![tree.root_id()];
        while let Some(id) = stack.pop() {
            if tree
                .tag_name(id)
                .is_some_and(|t| t.eq_ignore_ascii_case("datalist"))
                && tree.get_attribute(id, "id") == Some(list_attr)
            {
                return Some(Self::from_dom_datalist(tree, id));
            }
            for c in tree.children(id).into_iter().rev() {
                stack.push(c);
            }
        }
        None
    }

    /// Returns all non-disabled options.
    pub fn enabled_options(&self) -> Vec<&DatalistOption> {
        self.options.iter().filter(|o| !o.disabled).collect()
    }

    /// Filters options against `query` (case-insensitive) and ranks `Exact > Prefix > WordBoundary > Substring`.
    /// Empty query returns all non-disabled options in document order.
    pub fn filter(&self, query: &str) -> Vec<DatalistMatch> {
        let q_lower = query.trim().to_ascii_lowercase();
        let mut matches = Vec::new();
        for opt in &self.options {
            if opt.disabled || opt.value.is_empty() {
                continue;
            }
            if q_lower.is_empty() {
                matches.push(DatalistMatch {
                    option: opt.clone(),
                    match_kind: DatalistMatchKind::Prefix,
                    matched_label: false,
                });
                continue;
            }
            let val_lower = opt.value.to_ascii_lowercase();
            let lbl_lower = opt.label.to_ascii_lowercase();
            let val_rank = classify_substring_match(&val_lower, &q_lower);
            let lbl_rank = classify_substring_match(&lbl_lower, &q_lower);

            match (val_rank, lbl_rank) {
                (Some(vr), Some(lr)) => {
                    if vr <= lr {
                        matches.push(DatalistMatch {
                            option: opt.clone(),
                            match_kind: vr,
                            matched_label: false,
                        });
                    } else {
                        matches.push(DatalistMatch {
                            option: opt.clone(),
                            match_kind: lr,
                            matched_label: true,
                        });
                    }
                }
                (Some(vr), None) => matches.push(DatalistMatch {
                    option: opt.clone(),
                    match_kind: vr,
                    matched_label: false,
                }),
                (None, Some(lr)) => matches.push(DatalistMatch {
                    option: opt.clone(),
                    match_kind: lr,
                    matched_label: true,
                }),
                (None, None) => {}
            }
        }

        if !q_lower.is_empty() {
            matches.sort_by_key(|m| m.match_kind);
        }
        matches
    }
}

fn classify_substring_match(haystack: &str, needle: &str) -> Option<DatalistMatchKind> {
    if haystack == needle {
        return Some(DatalistMatchKind::Exact);
    }
    if haystack.starts_with(needle) {
        return Some(DatalistMatchKind::Prefix);
    }
    if let Some(pos) = haystack.find(needle) {
        let prev_is_sep = haystack[..pos]
            .chars()
            .next_back()
            .is_some_and(|c| !c.is_alphanumeric());
        if prev_is_sep {
            return Some(DatalistMatchKind::WordBoundary);
        }
        return Some(DatalistMatchKind::Substring);
    }
    None
}

/// Parsed `accept` attribute filter rule per WHATWG HTML §4.10.5.1.18.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptRule {
    /// File extension starting with `.`, stored lowercase (e.g., `".png"`).
    Extension(String),
    /// Any image MIME type (`image/*`).
    ImageWildcard,
    /// Any audio MIME type (`audio/*`).
    AudioWildcard,
    /// Any video MIME type (`video/*`).
    VideoWildcard,
    /// General type wildcard (`type/*`).
    TypeWildcard(String),
    /// Exact `type/subtype` MIME type, stored lowercase (e.g., `"application/pdf"`).
    ExactMime(String),
}

impl AcceptRule {
    /// Parses a comma-separated `accept` attribute string into normalized `AcceptRule`s.
    pub fn parse_list(raw: &str) -> Vec<Self> {
        let mut rules = Vec::new();
        for token in raw.split(',') {
            let trimmed = strip_leading_trailing_ascii_whitespace(token);
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with('.') && lower.len() > 1 {
                rules.push(Self::Extension(lower));
            } else if lower == "image/*" {
                rules.push(Self::ImageWildcard);
            } else if lower == "audio/*" {
                rules.push(Self::AudioWildcard);
            } else if lower == "video/*" {
                rules.push(Self::VideoWildcard);
            } else if let Some(prefix) = lower.strip_suffix("/*") {
                if !prefix.is_empty() {
                    rules.push(Self::TypeWildcard(prefix.to_string()));
                }
            } else if let Some((ty, sub)) = lower.split_once('/') {
                let sub_clean = sub.split(';').next().unwrap_or(sub).trim();
                if !ty.is_empty() && !sub_clean.is_empty() {
                    rules.push(Self::ExactMime(format!("{ty}/{sub_clean}")));
                }
            }
        }
        rules
    }

    /// Returns `true` if a file with `filename` and `mime_type` matches this accept rule.
    pub fn matches(&self, filename: &str, mime_type: &str) -> bool {
        let mime_base = mime_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match self {
            Self::Extension(ext) => filename.to_ascii_lowercase().ends_with(ext.as_str()),
            Self::ImageWildcard => mime_base.starts_with("image/"),
            Self::AudioWildcard => mime_base.starts_with("audio/"),
            Self::VideoWildcard => mime_base.starts_with("video/"),
            Self::TypeWildcard(prefix) => {
                mime_base
                    .split_once('/')
                    .is_some_and(|(t, _)| t == prefix.as_str())
            }
            Self::ExactMime(expected) => mime_base == *expected,
        }
    }
}

/// Error returned when attaching files to `<input type="file">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileValidationError {
    MultipleNotAllowed,
    RejectedByAccept { filename: String, mime_type: String },
}

impl fmt::Display for FileValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MultipleNotAllowed => {
                write!(f, "multiple files selected on single-file input")
            }
            Self::RejectedByAccept {
                filename,
                mime_type,
            } => write!(
                f,
                "file '{filename}' ({mime_type}) does not match accept filter"
            ),
        }
    }
}

impl std::error::Error for FileValidationError {}

/// Binary file payload attached to a form entry or `<input type="file">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormFile {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub last_modified: u64,
}

impl FormFile {
    /// Creates a new `FormFile` with default `last_modified = 0`.
    pub fn new(
        name: impl Into<String>,
        mime_type: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Self {
        let mime = mime_type.into();
        Self {
            name: name.into(),
            mime_type: if mime.is_empty() {
                "application/octet-stream".to_string()
            } else {
                mime
            },
            bytes,
            last_modified: 0,
        }
    }

    /// Creates an empty placeholder file per WHATWG `<input type="file">` with no selection.
    pub fn empty_placeholder() -> Self {
        Self {
            name: String::new(),
            mime_type: "application/octet-stream".to_string(),
            bytes: Vec::new(),
            last_modified: 0,
        }
    }

    /// Returns file byte length (`File.size`).
    pub fn size(&self) -> usize {
        self.bytes.len()
    }
}

/// State machine for `<input type="file">` supporting `multiple`, `accept` filtering,
/// and WHATWG `C:\fakepath\<filename>` `.value` reflection.
#[derive(Debug, Clone, Default)]
pub struct FileInputState {
    pub multiple: bool,
    pub accept_rules: Vec<AcceptRule>,
    files: Vec<FormFile>,
}

impl FileInputState {
    /// Creates a new `FileInputState` with `multiple` and raw `accept` attribute string.
    pub fn new(multiple: bool, accept: Option<&str>) -> Self {
        let accept_rules = accept.map(AcceptRule::parse_list).unwrap_or_default();
        Self {
            multiple,
            accept_rules,
            files: Vec::new(),
        }
    }

    /// Returns `true` if `file` passes `accept_rules` (or `accept_rules` is empty).
    pub fn is_file_accepted(&self, file: &FormFile) -> bool {
        if self.accept_rules.is_empty() {
            return true;
        }
        self.accept_rules
            .iter()
            .any(|rule| rule.matches(&file.name, &file.mime_type))
    }

    /// Filters a candidate list of files, returning only those accepted by `accept_rules`.
    /// When `multiple == false`, returns at most the first accepted file.
    pub fn filter_accepted(&self, candidates: Vec<FormFile>) -> Vec<FormFile> {
        let mut out: Vec<FormFile> = candidates
            .into_iter()
            .filter(|f| self.is_file_accepted(f))
            .collect();
        if !self.multiple && out.len() > 1 {
            out.truncate(1);
        }
        out
    }

    /// Sets selected files strictly, rejecting `> 1` file when `!multiple` or any file
    /// violating `accept_rules`.
    pub fn set_files_strict(&mut self, files: Vec<FormFile>) -> Result<(), FileValidationError> {
        if !self.multiple && files.len() > 1 {
            return Err(FileValidationError::MultipleNotAllowed);
        }
        for f in &files {
            if !self.is_file_accepted(f) {
                return Err(FileValidationError::RejectedByAccept {
                    filename: f.name.clone(),
                    mime_type: f.mime_type.clone(),
                });
            }
        }
        self.files = files;
        Ok(())
    }

    /// Sets selected files after filtering by `accept` and `multiple`.
    pub fn set_files_filtered(&mut self, files: Vec<FormFile>) {
        self.files = self.filter_accepted(files);
    }

    /// Clears selected files.
    pub fn clear(&mut self) {
        self.files.clear();
    }

    /// Returns currently selected files.
    pub fn files(&self) -> &[FormFile] {
        &self.files
    }

    /// Returns the number of selected files.
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Returns `true` if no files are selected.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Returns the DOM `HTMLInputElement.value` string (`""` or `"C:\\fakepath\\<first_name>"`)
    /// per WHATWG HTML §4.10.5.1.18.
    pub fn dom_value(&self) -> String {
        let Some(first) = self.files.first() else {
            return String::new();
        };
        format!("C:\\fakepath\\{}", first.name)
    }
}

/// Option record inside `<select>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOptionItem {
    pub node_id: NodeId,
    pub value: String,
    pub label: String,
    pub selected: bool,
    pub default_selected: bool,
    pub disabled: bool,
    pub is_placeholder_label_option: bool,
}

/// Control state machine for `<select>` (single & `multiple`, `<optgroup disabled>`,
/// placeholder label option detection for `required`).
#[derive(Debug, Clone, Default)]
pub struct SelectControlState {
    pub multiple: bool,
    pub size: usize,
    pub options: Vec<SelectOptionItem>,
}

impl SelectControlState {
    /// Builds `SelectControlState` from a `<select>` element in `DomTree`.
    pub fn from_dom(tree: &DomTree, select_id: NodeId) -> Self {
        let multiple = tree.get_attribute(select_id, "multiple").is_some();
        let size = tree
            .get_attribute(select_id, "size")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(if multiple { 4 } else { 1 });

        let mut options = Vec::new();
        let mut first_option_seen = false;
        for child in tree.children(select_id) {
            if tree
                .tag_name(child)
                .is_some_and(|t| t.eq_ignore_ascii_case("option"))
            {
                let item = build_select_option_item(tree, child, false, !first_option_seen && !multiple);
                first_option_seen = true;
                options.push(item);
            } else if tree
                .tag_name(child)
                .is_some_and(|t| t.eq_ignore_ascii_case("optgroup"))
            {
                let group_disabled = tree.get_attribute(child, "disabled").is_some();
                for opt_child in tree.children(child) {
                    if tree
                        .tag_name(opt_child)
                        .is_some_and(|t| t.eq_ignore_ascii_case("option"))
                    {
                        let item = build_select_option_item(tree, opt_child, group_disabled, false);
                        first_option_seen = true;
                        options.push(item);
                    }
                }
            }
        }

        // Enforce single-selection normalization:
        // - If `!multiple`: at most one selected (last wins); if none selected and `size == 1`,
        //   select first non-disabled option.
        if !multiple {
            let last_sel = options.iter().rposition(|o| o.selected);
            for (idx, opt) in options.iter_mut().enumerate() {
                opt.selected = Some(idx) == last_sel;
            }
            if last_sel.is_none()
                && size <= 1
                && let Some(first_enabled) = options.iter_mut().find(|o| !o.disabled)
            {
                first_enabled.selected = true;
            }
        }

        Self {
            multiple,
            size,
            options,
        }
    }

    /// Returns the first selected option's value (`HTMLSelectElement.value`).
    pub fn selected_value(&self) -> Option<String> {
        self.options
            .iter()
            .find(|o| o.selected)
            .map(|o| o.value.clone())
    }

    /// Returns all selected option values (excluding disabled options for form submission).
    pub fn submittable_values(&self) -> Vec<String> {
        self.options
            .iter()
            .filter(|o| o.selected && !o.disabled)
            .map(|o| o.value.clone())
            .collect()
    }

    /// Returns `true` if the `<select>` has a selected, non-disabled, non-placeholder-label option
    /// (WHATWG HTML §4.10.7 required constraint check).
    pub fn has_non_placeholder_selection(&self) -> bool {
        self.options
            .iter()
            .any(|o| o.selected && !o.disabled && !o.is_placeholder_label_option)
    }

    /// Selects option at `index` (clearing others when `!multiple`).
    pub fn select_index(&mut self, index: usize) -> bool {
        let Some(target) = self.options.get(index) else {
            return false;
        };
        if target.disabled {
            return false;
        }
        if !self.multiple {
            for opt in &mut self.options {
                opt.selected = false;
            }
        }
        if let Some(opt) = self.options.get_mut(index) {
            opt.selected = true;
        }
        true
    }

    /// Resets `<select>` back to `default_selected` states.
    pub fn reset(&mut self) {
        for opt in &mut self.options {
            opt.selected = opt.default_selected;
        }
        if !self.multiple {
            let last_sel = self.options.iter().rposition(|o| o.selected);
            for (idx, opt) in self.options.iter_mut().enumerate() {
                opt.selected = Some(idx) == last_sel;
            }
            if last_sel.is_none()
                && self.size <= 1
                && let Some(first_enabled) = self.options.iter_mut().find(|o| !o.disabled)
            {
                first_enabled.selected = true;
            }
        }
    }
}

fn build_select_option_item(
    tree: &DomTree,
    option_id: NodeId,
    parent_group_disabled: bool,
    is_first_direct_child_in_single_select: bool,
) -> SelectOptionItem {
    let text = collect_text_content(tree, option_id).trim().to_string();
    let value = tree
        .get_attribute(option_id, "value")
        .map(str::to_string)
        .unwrap_or_else(|| text.clone());
    let label = tree
        .get_attribute(option_id, "label")
        .map(str::to_string)
        .unwrap_or(text);
    let selected = tree.get_attribute(option_id, "selected").is_some();
    let disabled = parent_group_disabled || tree.get_attribute(option_id, "disabled").is_some();
    let is_placeholder_label_option =
        is_first_direct_child_in_single_select && value.is_empty();

    SelectOptionItem {
        node_id: option_id,
        value,
        label,
        selected,
        default_selected: selected,
        disabled,
        is_placeholder_label_option,
    }
}

// ============================================================================
// Section 8: FormData, Form Encoding/Multipart Roundtrip, ElementInternals & Submit
// ============================================================================

/// Form submission encoding type (`enctype` / `formenctype`) per WHATWG HTML §4.10.18.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FormEncoding {
    #[default]
    UrlEncoded,
    MultipartFormData,
    TextPlain,
}

impl FormEncoding {
    /// Parses `enctype` / `formenctype` ASCII-case-insensitively with WHATWG fallback to `UrlEncoded`.
    pub fn from_attr(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::UrlEncoded;
        };
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "multipart/form-data" => Self::MultipartFormData,
            "text/plain" => Self::TextPlain,
            _ => Self::UrlEncoded,
        }
    }

    /// Returns the MIME media type string for this encoding.
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::UrlEncoded => "application/x-www-form-urlencoded",
            Self::MultipartFormData => "multipart/form-data",
            Self::TextPlain => "text/plain",
        }
    }
}

/// Form submission HTTP/dialog method (`method` / `formmethod`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SubmissionMethod {
    #[default]
    Get,
    Post,
    Dialog,
}

impl SubmissionMethod {
    /// Parses `method` / `formmethod` with WHATWG fallback to `Get`.
    pub fn from_attr(raw: Option<&str>) -> Self {
        let Some(raw) = raw else {
            return Self::Get;
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "post" => Self::Post,
            "dialog" => Self::Dialog,
            _ => Self::Get,
        }
    }
}

/// Value stored inside a `FormEntry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormEntryValue {
    Text(String),
    File(FormFile),
}

impl FormEntryValue {
    /// Returns the string slice if this entry is `Text`, or `None` if `File`.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            Self::File(_) => None,
        }
    }

    /// Returns the `FormFile` reference if this entry is `File`, or `None` if `Text`.
    pub fn as_file(&self) -> Option<&FormFile> {
        match self {
            Self::File(f) => Some(f),
            Self::Text(_) => None,
        }
    }
}

/// A single `(name, value)` pair in a WHATWG `FormData` entry list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEntry {
    pub name: String,
    pub value: FormEntryValue,
}

/// Value passed to `ElementInternals::set_form_value(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalsFormValue {
    Text(String),
    File(FormFile),
    FormData(FormDataSet),
}

/// Form-associated custom element internals (`HTMLElement.attachInternals()`),
/// supporting `setFormValue`, `setValidity`, `checkValidity`, `reportValidity`, and `CustomStateSet`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElementInternals {
    pub form: Option<NodeId>,
    pub form_value: Option<InternalsFormValue>,
    pub form_state: Option<InternalsFormValue>,
    pub validity: ValidityState,
    pub validation_message: String,
    pub validation_anchor: Option<NodeId>,
    pub shadow_host: Option<NodeId>,
    pub states: HashSet<String>,
    pub aria_role: Option<String>,
    pub aria_label: Option<String>,
    pub aria_disabled: Option<String>,
}

impl ElementInternals {
    /// Creates a new `ElementInternals` bound to optional owning `<form>`.
    pub fn new(form: Option<NodeId>) -> Self {
        Self {
            form,
            ..Default::default()
        }
    }

    /// `ElementInternals.setFormValue(value, state)` per WHATWG HTML §4.13.4.
    /// When `value` is `None`, the element submits no entry; when `state` is `None`,
    /// `form_state` mirrors `form_value`.
    pub fn set_form_value(
        &mut self,
        value: Option<InternalsFormValue>,
        state: Option<InternalsFormValue>,
    ) {
        self.form_value = value;
        self.form_state = state.or_else(|| self.form_value.clone());
    }

    /// Convenience helper to set a plain string form value (`setFormValue("abc")`).
    pub fn set_text_value(&mut self, value: impl Into<String>) {
        let v = InternalsFormValue::Text(value.into());
        self.set_form_value(Some(v), None);
    }

    /// `ElementInternals.setValidity(flags, message, anchor)` per WHATWG HTML §4.13.4.
    /// If all flags are valid (`false`), `validation_message` is cleared to `""`.
    pub fn set_validity(
        &mut self,
        flags: ValidityState,
        message: impl Into<String>,
        anchor: Option<NodeId>,
    ) -> Result<(), String> {
        let msg = message.into();
        if !flags.valid() && msg.is_empty() {
            return Err(
                "TypeError: validation message must be non-empty when setting an invalid ValidityState"
                    .to_string(),
            );
        }
        if flags.valid() {
            self.validity = ValidityState::new();
            self.validation_message.clear();
            self.validation_anchor = None;
        } else {
            self.validity = flags;
            self.validation_message = msg;
            self.validation_anchor = anchor;
        }
        Ok(())
    }

    /// Returns `true` if `validity.valid()`.
    pub fn check_validity(&self) -> bool {
        self.validity.valid()
    }

    /// Returns `(valid, validation_message)` for reporting UI feedback.
    pub fn report_validity(&self) -> (bool, &str) {
        (self.validity.valid(), &self.validation_message)
    }

    /// Adds a custom state token to `ElementInternals.states` (`:state(token)`).
    pub fn add_state(&mut self, state: impl Into<String>) {
        self.states.insert(state.into());
    }

    /// Removes a custom state token from `ElementInternals.states`.
    pub fn remove_state(&mut self, state: &str) -> bool {
        self.states.remove(state)
    }

    /// Checks whether a custom state token is present.
    pub fn has_state(&self, state: &str) -> bool {
        self.states.contains(state)
    }
}

/// Optional runtime overrides for DOM controls whose live JS state differs from content attributes
/// (e.g., edited `.value`, checked `.checked`, `<input type="file">` files, `<select>` selection).
#[derive(Debug, Clone, Default)]
pub struct ControlRuntimeOverrides {
    pub values: HashMap<NodeId, String>,
    pub checked: HashMap<NodeId, bool>,
    pub files: HashMap<NodeId, Vec<FormFile>>,
    pub select_values: HashMap<NodeId, Vec<String>>,
    pub disabled: HashMap<NodeId, bool>,
}

/// Coordinates `(x, y)` from an `<input type="image">` click submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImageSubmitCoords {
    pub x: i32,
    pub y: i32,
}

/// Submitter descriptor passed to entry list construction and form submission.
#[derive(Debug, Clone, Copy, Default)]
pub struct SubmitterInfo {
    pub node_id: Option<NodeId>,
    pub image_coords: Option<ImageSubmitCoords>,
}

/// Error returned while parsing `multipart/form-data`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultipartParseError {
    InvalidContentType,
    MissingBoundary,
    InvalidBoundary,
    MalformedHeaders(String),
    UnexpectedEof,
}

impl fmt::Display for MultipartParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidContentType => write!(f, "Content-Type is not multipart/form-data"),
            Self::MissingBoundary => write!(f, "missing boundary parameter in Content-Type"),
            Self::InvalidBoundary => write!(f, "invalid RFC 7578 multipart boundary"),
            Self::MalformedHeaders(m) => write!(f, "malformed multipart part headers: {m}"),
            Self::UnexpectedEof => write!(f, "unexpected EOF while parsing multipart body"),
        }
    }
}

impl std::error::Error for MultipartParseError {}

/// Ordered list of `FormEntry` items implementing both the JS `FormData` API
/// (`append`, `delete`, `get`, `getAll`, `has`, `set`) and WHATWG serialization
/// (`application/x-www-form-urlencoded`, `multipart/form-data` RFC 7578, `text/plain`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormDataSet {
    entries: Vec<FormEntry>,
}

impl FormDataSet {
    /// Creates an empty `FormDataSet`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a `FormDataSet` from an explicit `Vec<FormEntry>`.
    pub fn from_entries(entries: Vec<FormEntry>) -> Self {
        Self { entries }
    }

    /// `FormData.append(name, value)` — appends a text entry (normalizing newlines to CRLF
    /// only during form entry list construction; `append` preserves string value per XMLHttpRequest/Fetch).
    pub fn append(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.entries.push(FormEntry {
            name: name.into(),
            value: FormEntryValue::Text(value.into()),
        });
    }

    /// `FormData.append(name, blob, filename)` — appends a file entry.
    pub fn append_file(&mut self, name: impl Into<String>, file: FormFile) {
        self.entries.push(FormEntry {
            name: name.into(),
            value: FormEntryValue::File(file),
        });
    }

    /// `FormData.delete(name)` — removes all entries matching `name`.
    pub fn delete(&mut self, name: &str) {
        self.entries.retain(|e| e.name != name);
    }

    /// `FormData.get(name)` — returns the first value associated with `name`.
    pub fn get(&self, name: &str) -> Option<&FormEntryValue> {
        self.entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| &e.value)
    }

    /// `FormData.getAll(name)` — returns all values associated with `name` in insertion order.
    pub fn get_all(&self, name: &str) -> Vec<&FormEntryValue> {
        self.entries
            .iter()
            .filter(|e| e.name == name)
            .map(|e| &e.value)
            .collect()
    }

    /// `FormData.has(name)` — returns `true` if at least one entry has `name`.
    pub fn has(&self, name: &str) -> bool {
        self.entries.iter().any(|e| e.name == name)
    }

    /// `FormData.set(name, value)` — replaces the first occurrence of `name` (and removes
    /// any subsequent occurrences), or appends at the end if `name` is not yet present.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.set_entry_value(name.into(), FormEntryValue::Text(value.into()));
    }

    /// `FormData.set(name, file)` — file variant of `FormData.set`.
    pub fn set_file(&mut self, name: impl Into<String>, file: FormFile) {
        self.set_entry_value(name.into(), FormEntryValue::File(file));
    }

    fn set_entry_value(&mut self, name: String, value: FormEntryValue) {
        let mut replaced = false;
        let mut i = 0usize;
        while i < self.entries.len() {
            if self.entries[i].name == name {
                if !replaced {
                    self.entries[i].value = value.clone();
                    replaced = true;
                    i += 1;
                } else {
                    self.entries.remove(i);
                }
            } else {
                i += 1;
            }
        }
        if !replaced {
            self.entries.push(FormEntry { name, value });
        }
    }

    /// Returns all entries in order.
    pub fn entries(&self) -> &[FormEntry] {
        &self.entries
    }

    /// Returns an iterator over all entry names in order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }

    /// Returns an iterator over all entry values in order.
    pub fn values(&self) -> impl Iterator<Item = &FormEntryValue> {
        self.entries.iter().map(|e| &e.value)
    }

    /// Returns the total entry count.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Implements WHATWG HTML §4.10.21.4 "constructing the entry list" for `<form>` `form_id`.
    pub fn construct_entry_list(
        tree: &DomTree,
        form_id: NodeId,
        submitter: SubmitterInfo,
        custom_internals: &HashMap<NodeId, ElementInternals>,
        overrides: Option<&ControlRuntimeOverrides>,
    ) -> Self {
        let controls = collect_form_associated_controls(tree, form_id, custom_internals);
        let radio_coord = RadioGroupCoordinator::from_dom(tree, Some(form_id));
        let mut dataset = Self::new();

        for ctrl_id in controls {
            let is_disabled = overrides
                .and_then(|o| o.disabled.get(&ctrl_id).copied())
                .unwrap_or_else(|| tree.get_attribute(ctrl_id, "disabled").is_some())
                || is_disabled_by_ancestor_fieldset(tree, ctrl_id);

            if is_disabled || has_ancestor_tag(tree, ctrl_id, "datalist") {
                continue;
            }

            // Form-associated custom element via ElementInternals.
            if let Some(internals) = custom_internals.get(&ctrl_id) {
                if let Some(ref fval) = internals.form_value {
                    match fval {
                        InternalsFormValue::Text(s) => {
                            let name = tree.get_attribute(ctrl_id, "name").unwrap_or("");
                            if !name.is_empty() {
                                dataset.append(
                                    normalize_newlines_crlf(name),
                                    normalize_newlines_crlf(s),
                                );
                            }
                        }
                        InternalsFormValue::File(f) => {
                            let name = tree.get_attribute(ctrl_id, "name").unwrap_or("");
                            if !name.is_empty() {
                                dataset.append_file(normalize_newlines_crlf(name), f.clone());
                            }
                        }
                        InternalsFormValue::FormData(nested) => {
                            for entry in nested.entries() {
                                match &entry.value {
                                    FormEntryValue::Text(s) => dataset.append(
                                        normalize_newlines_crlf(&entry.name),
                                        normalize_newlines_crlf(s),
                                    ),
                                    FormEntryValue::File(f) => dataset.append_file(
                                        normalize_newlines_crlf(&entry.name),
                                        f.clone(),
                                    ),
                                }
                            }
                        }
                    }
                }
                continue;
            }

            let tag = tree.tag_name(ctrl_id).unwrap_or("");
            let type_attr = tree.get_attribute(ctrl_id, "type");
            let Some(kind) = ControlKind::from_element(tag, type_attr, false) else {
                continue;
            };
            if !kind.is_submittable() {
                continue;
            }

            let is_submitter = submitter.node_id == Some(ctrl_id);
            let name = tree.get_attribute(ctrl_id, "name").unwrap_or("");

            // Buttons are only submitted if they are the submitter.
            match kind {
                ControlKind::Button(_) => {
                    if !is_submitter || name.is_empty() {
                        continue;
                    }
                    let val = overrides
                        .and_then(|o| o.values.get(&ctrl_id).cloned())
                        .or_else(|| tree.get_attribute(ctrl_id, "value").map(str::to_string))
                        .unwrap_or_default();
                    dataset.append(normalize_newlines_crlf(name), normalize_newlines_crlf(&val));
                    continue;
                }
                ControlKind::Input(InputType::Submit | InputType::Reset | InputType::Button) => {
                    if !is_submitter || name.is_empty() {
                        continue;
                    }
                    let val = overrides
                        .and_then(|o| o.values.get(&ctrl_id).cloned())
                        .or_else(|| tree.get_attribute(ctrl_id, "value").map(str::to_string))
                        .unwrap_or_default();
                    dataset.append(normalize_newlines_crlf(name), normalize_newlines_crlf(&val));
                    continue;
                }
                ControlKind::Input(InputType::Image) => {
                    if !is_submitter {
                        continue;
                    }
                    let coords = submitter.image_coords.unwrap_or_default();
                    let (x_name, y_name) = if name.is_empty() {
                        ("x".to_string(), "y".to_string())
                    } else {
                        let norm = normalize_newlines_crlf(name);
                        (format!("{norm}.x"), format!("{norm}.y"))
                    };
                    dataset.append(x_name, coords.x.to_string());
                    dataset.append(y_name, coords.y.to_string());
                    continue;
                }
                _ => {}
            }

            // All other non-image controls require a non-empty `name`.
            if name.is_empty() {
                continue;
            }
            let norm_name = normalize_newlines_crlf(name);

            match kind {
                ControlKind::Input(InputType::Checkbox) => {
                    let is_checked = overrides
                        .and_then(|o| o.checked.get(&ctrl_id).copied())
                        .unwrap_or_else(|| tree.get_attribute(ctrl_id, "checked").is_some());
                    if is_checked {
                        let val = overrides
                            .and_then(|o| o.values.get(&ctrl_id).cloned())
                            .or_else(|| tree.get_attribute(ctrl_id, "value").map(str::to_string))
                            .unwrap_or_else(|| "on".to_string());
                        dataset.append(norm_name, normalize_newlines_crlf(&val));
                    }
                }
                ControlKind::Input(InputType::Radio) => {
                    let is_checked = overrides
                        .and_then(|o| o.checked.get(&ctrl_id).copied())
                        .unwrap_or_else(|| {
                            radio_coord.selected_in_group(Some(form_id), name) == Some(ctrl_id)
                        });
                    if is_checked {
                        let val = overrides
                            .and_then(|o| o.values.get(&ctrl_id).cloned())
                            .or_else(|| tree.get_attribute(ctrl_id, "value").map(str::to_string))
                            .unwrap_or_else(|| "on".to_string());
                        dataset.append(norm_name, normalize_newlines_crlf(&val));
                    }
                }
                ControlKind::Input(InputType::File) => {
                    let files = overrides
                        .and_then(|o| o.files.get(&ctrl_id))
                        .cloned()
                        .unwrap_or_default();
                    if files.is_empty() {
                        dataset.append_file(norm_name, FormFile::empty_placeholder());
                    } else {
                        for f in files {
                            dataset.append_file(norm_name.clone(), f);
                        }
                    }
                }
                ControlKind::Input(InputType::Hidden) => {
                    if name.eq_ignore_ascii_case("_charset_") {
                        dataset.append(norm_name, "UTF-8");
                    } else {
                        let val = overrides
                            .and_then(|o| o.values.get(&ctrl_id).cloned())
                            .or_else(|| tree.get_attribute(ctrl_id, "value").map(str::to_string))
                            .unwrap_or_default();
                        dataset.append(norm_name, normalize_newlines_crlf(&val));
                    }
                }
                ControlKind::Select => {
                    if let Some(sel_vals) = overrides.and_then(|o| o.select_values.get(&ctrl_id)) {
                        for v in sel_vals {
                            dataset.append(norm_name.clone(), normalize_newlines_crlf(v));
                        }
                    } else {
                        let st = SelectControlState::from_dom(tree, ctrl_id);
                        for v in st.submittable_values() {
                            dataset.append(norm_name.clone(), normalize_newlines_crlf(&v));
                        }
                    }
                }
                ControlKind::Textarea => {
                    let raw = overrides
                        .and_then(|o| o.values.get(&ctrl_id).cloned())
                        .unwrap_or_else(|| collect_text_content(tree, ctrl_id));
                    dataset.append(norm_name, normalize_newlines_crlf(&raw));
                    maybe_append_dirname(tree, ctrl_id, &mut dataset);
                }
                ControlKind::Input(it) => {
                    let raw = overrides
                        .and_then(|o| o.values.get(&ctrl_id).cloned())
                        .or_else(|| tree.get_attribute(ctrl_id, "value").map(str::to_string))
                        .unwrap_or_default();
                    let sanitized = sanitize_input_value(it, &raw);
                    dataset.append(norm_name, normalize_newlines_crlf(&sanitized));
                    if matches!(it, InputType::Text | InputType::Search) {
                        maybe_append_dirname(tree, ctrl_id, &mut dataset);
                    }
                }
                ControlKind::Object
                | ControlKind::FormAssociatedCustom
                | ControlKind::Output
                | ControlKind::Fieldset
                | ControlKind::Button(_) => {}
            }
        }

        dataset
    }

    /// Serializes as `application/x-www-form-urlencoded` per WHATWG URL §5.
    /// File entries serialize their filename per WHATWG HTML §4.10.21.5.
    pub fn to_url_encoded(&self) -> String {
        let mut out = String::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            if idx > 0 {
                out.push('&');
            }
            url_encode_component(&entry.name, &mut out);
            out.push('=');
            let val_str = match &entry.value {
                FormEntryValue::Text(s) => s.as_str(),
                FormEntryValue::File(f) => f.name.as_str(),
            };
            url_encode_component(val_str, &mut out);
        }
        out
    }

    /// Parses an `application/x-www-form-urlencoded` payload back into a `FormDataSet`.
    pub fn from_url_encoded(raw: &str) -> Self {
        let mut dataset = Self::new();
        if raw.is_empty() {
            return dataset;
        }
        for pair in raw.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k_raw, v_raw) = match pair.split_once('=') {
                Some((k, v)) => (k, v),
                None => (pair, ""),
            };
            let k = url_decode_component(k_raw);
            let v = url_decode_component(v_raw);
            dataset.append(k, v);
        }
        dataset
    }

    /// Serializes as `text/plain` per WHATWG HTML §4.10.21.7.
    pub fn to_text_plain(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            out.push_str(&entry.name);
            out.push('=');
            match &entry.value {
                FormEntryValue::Text(s) => out.push_str(s),
                FormEntryValue::File(f) => out.push_str(&f.name),
            }
            out.push_str("\r\n");
        }
        out
    }

    /// Generates an RFC 7578-compliant multipart boundary guaranteed not to collide with
    /// any byte sequence inside this `FormDataSet`.
    pub fn generate_safe_boundary(&self) -> String {
        // Compute a deterministic FNV-1a 64-bit digest over entry names/sizes so boundaries are
        // high-entropy, ASCII alphanumeric (<= 70 chars per RFC 2046 §5.1.1), and never collide.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for entry in &self.entries {
            for b in entry.name.as_bytes() {
                hash ^= *b as u64;
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            match &entry.value {
                FormEntryValue::Text(s) => {
                    for b in s.as_bytes() {
                        hash ^= *b as u64;
                        hash = hash.wrapping_mul(0x0100_0000_01b3);
                    }
                }
                FormEntryValue::File(f) => {
                    for b in f.bytes.iter().take(64) {
                        hash ^= *b as u64;
                        hash = hash.wrapping_mul(0x0100_0000_01b3);
                    }
                }
            }
        }
        let mut nonce = 0u64;
        loop {
            let candidate = format!("----NirvanaFormBoundary{:016x}{:04x}", hash, nonce);
            if !self.contains_boundary_bytes(candidate.as_bytes()) {
                return candidate;
            }
            nonce = nonce.wrapping_add(1);
        }
    }

    fn contains_boundary_bytes(&self, boundary: &[u8]) -> bool {
        for entry in &self.entries {
            if contains_subslice(entry.name.as_bytes(), boundary) {
                return true;
            }
            match &entry.value {
                FormEntryValue::Text(s) => {
                    if contains_subslice(s.as_bytes(), boundary) {
                        return true;
                    }
                }
                FormEntryValue::File(f) => {
                    if contains_subslice(&f.bytes, boundary)
                        || contains_subslice(f.name.as_bytes(), boundary)
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Encodes the `FormDataSet` into `(content_type_header, body_bytes)` using RFC 7578
    /// `multipart/form-data` with a collision-free boundary.
    pub fn to_multipart_form_data(&self) -> (String, Vec<u8>) {
        let boundary = self.generate_safe_boundary();
        let body = self.to_multipart_with_boundary(&boundary);
        let content_type = format!("multipart/form-data; boundary={boundary}");
        (content_type, body)
    }

    /// Encodes the `FormDataSet` using an explicit `boundary` per RFC 7578.
    pub fn to_multipart_with_boundary(&self, boundary: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for entry in &self.entries {
            out.extend_from_slice(b"--");
            out.extend_from_slice(boundary.as_bytes());
            out.extend_from_slice(b"\r\n");

            out.extend_from_slice(b"Content-Disposition: form-data; name=\"");
            out.extend_from_slice(escape_multipart_param(&entry.name).as_bytes());
            out.push(b'"');

            match &entry.value {
                FormEntryValue::Text(s) => {
                    out.extend_from_slice(b"\r\n\r\n");
                    out.extend_from_slice(s.as_bytes());
                    out.extend_from_slice(b"\r\n");
                }
                FormEntryValue::File(file) => {
                    out.extend_from_slice(b"; filename=\"");
                    out.extend_from_slice(escape_multipart_param(&file.name).as_bytes());
                    out.push(b'"');
                    out.extend_from_slice(b"\r\nContent-Type: ");
                    let safe_mime = file.mime_type.replace(['\r', '\n'], "");
                    out.extend_from_slice(safe_mime.as_bytes());
                    out.extend_from_slice(b"\r\n\r\n");
                    out.extend_from_slice(&file.bytes);
                    out.extend_from_slice(b"\r\n");
                }
            }
        }
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"--\r\n");
        out
    }

    /// Parses an RFC 7578 `multipart/form-data` body given its `Content-Type` header
    /// (supporting quoted or unquoted `boundary=...`), enabling lossless roundtrips.
    pub fn from_multipart_form_data(
        content_type: &str,
        body: &[u8],
    ) -> Result<Self, MultipartParseError> {
        let boundary = extract_multipart_boundary(content_type)?;
        Self::from_multipart_with_boundary(&boundary, body)
    }

    /// Parses an RFC 7578 `multipart/form-data` body given an explicit `boundary`.
    pub fn from_multipart_with_boundary(
        boundary: &str,
        body: &[u8],
    ) -> Result<Self, MultipartParseError> {
        if boundary.is_empty() || boundary.len() > 70 {
            return Err(MultipartParseError::InvalidBoundary);
        }
        let dash_boundary = format!("--{boundary}");
        let delim = dash_boundary.as_bytes();

        let first_pos = find_subslice(body, delim).ok_or(MultipartParseError::UnexpectedEof)?;
        let mut cursor = first_pos + delim.len();

        let mut dataset = Self::new();
        loop {
            if body.get(cursor..cursor + 2) == Some(b"--") {
                break;
            }
            if body.get(cursor..cursor + 2) == Some(b"\r\n") {
                cursor += 2;
            } else if body.get(cursor..cursor + 1) == Some(b"\n") {
                cursor += 1;
            } else {
                return Err(MultipartParseError::UnexpectedEof);
            }

            // Locate header/body separator `\r\n\r\n`.
            let header_end_rel = find_subslice(&body[cursor..], b"\r\n\r\n")
                .ok_or(MultipartParseError::UnexpectedEof)?;
            let header_bytes = &body[cursor..cursor + header_end_rel];
            let header_str = std::str::from_utf8(header_bytes)
                .map_err(|_| MultipartParseError::MalformedHeaders("non-UTF-8 headers".into()))?;
            cursor += header_end_rel + 4;

            // Find next boundary `\r\n--boundary` (preferred per RFC 7578) or `--boundary`.
            let crlf_delim = {
                let mut v = Vec::with_capacity(2 + delim.len());
                v.extend_from_slice(b"\r\n");
                v.extend_from_slice(delim);
                v
            };
            let (payload, next_cursor) =
                if let Some(rel) = find_subslice(&body[cursor..], &crlf_delim) {
                    (&body[cursor..cursor + rel], cursor + rel + 2 + delim.len())
                } else {
                    return Err(MultipartParseError::UnexpectedEof);
                };
            cursor = next_cursor;

            let (name, filename, part_content_type) = parse_multipart_part_headers(header_str)?;
            if let Some(fname) = filename {
                let mime = part_content_type.unwrap_or_else(|| "application/octet-stream".into());
                dataset.append_file(name, FormFile::new(fname, mime, payload.to_vec()));
            } else {
                let text = String::from_utf8_lossy(payload).into_owned();
                dataset.append(name, text);
            }
        }
        Ok(dataset)
    }
}

fn maybe_append_dirname(tree: &DomTree, ctrl_id: NodeId, dataset: &mut FormDataSet) {
    let Some(dirname) = tree.get_attribute(ctrl_id, "dirname").filter(|s| !s.is_empty()) else {
        return;
    };
    let dir = resolve_element_directionality(tree, ctrl_id);
    dataset.append(normalize_newlines_crlf(dirname), dir);
}

fn resolve_element_directionality(tree: &DomTree, node: NodeId) -> &'static str {
    let mut cur = Some(node);
    while let Some(id) = cur {
        if let Some(dir) = tree.get_attribute(id, "dir") {
            let trimmed = dir.trim();
            if trimmed.eq_ignore_ascii_case("rtl") {
                return "rtl";
            }
            if trimmed.eq_ignore_ascii_case("ltr") {
                return "ltr";
            }
        }
        cur = tree.parent(id);
    }
    "ltr"
}

fn url_encode_component(input: &str, out: &mut String) {
    for &b in input.as_bytes() {
        if b == b' ' {
            out.push('+');
        } else if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
}

fn url_decode_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let hi = (bytes[i + 1] as char).to_digit(16).unwrap_or(0) as u8;
            let lo = (bytes[i + 2] as char).to_digit(16).unwrap_or(0) as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn escape_multipart_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("%22"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_multipart_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            match &bytes[i + 1..i + 3] {
                b"22" => {
                    out.push('"');
                    i += 3;
                    continue;
                }
                b"0D" | b"0d" => {
                    out.push('\r');
                    i += 3;
                    continue;
                }
                b"0A" | b"0a" => {
                    out.push('\n');
                    i += 3;
                    continue;
                }
                _ => {}
            }
        } else if bytes[i] == b'\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        let ch = s[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_multipart_boundary(content_type: &str) -> Result<String, MultipartParseError> {
    let mut parts = content_type.split(';');
    let media_type = parts
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media_type != "multipart/form-data" {
        return Err(MultipartParseError::InvalidContentType);
    }
    for param in parts {
        let trimmed = param.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("boundary")
        {
            let val = v.trim();
            let unquoted = if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
                &val[1..val.len() - 1]
            } else {
                val
            };
            if unquoted.is_empty() || unquoted.len() > 70 {
                return Err(MultipartParseError::InvalidBoundary);
            }
            return Ok(unquoted.to_string());
        }
    }
    Err(MultipartParseError::MissingBoundary)
}

fn parse_multipart_part_headers(
    headers: &str,
) -> Result<(String, Option<String>, Option<String>), MultipartParseError> {
    let mut name: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut content_type: Option<String> = None;

    for line in headers.split("\r\n") {
        let Some((hdr_name, hdr_val)) = line.split_once(':') else {
            continue;
        };
        let hdr_lower = hdr_name.trim().to_ascii_lowercase();
        let hdr_val = hdr_val.trim();
        if hdr_lower == "content-disposition" {
            for seg in split_header_params(hdr_val) {
                if let Some((pk, pv)) = seg.split_once('=') {
                    let pk_lower = pk.trim().to_ascii_lowercase();
                    let pv_trim = pv.trim();
                    let unquoted = if pv_trim.starts_with('"')
                        && pv_trim.ends_with('"')
                        && pv_trim.len() >= 2
                    {
                        &pv_trim[1..pv_trim.len() - 1]
                    } else {
                        pv_trim
                    };
                    if pk_lower == "name" {
                        name = Some(unescape_multipart_param(unquoted));
                    } else if pk_lower == "filename" {
                        filename = Some(unescape_multipart_param(unquoted));
                    }
                }
            }
        } else if hdr_lower == "content-type" {
            content_type = Some(hdr_val.to_string());
        }
    }

    let name = name.ok_or_else(|| {
        MultipartParseError::MalformedHeaders("missing Content-Disposition name parameter".into())
    })?;
    Ok((name, filename, content_type))
}

fn split_header_params(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut start = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_quotes = !in_quotes;
        } else if bytes[i] == b';' && !in_quotes {
            out.push(&s[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    if start <= s.len() {
        out.push(&s[start..]);
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut offset = 0usize;
    while let Some(pos) = memchr::memchr(first, &haystack[offset..]) {
        let abs = offset + pos;
        if abs + needle.len() > haystack.len() {
            return None;
        }
        if &haystack[abs..abs + needle.len()] == needle {
            return Some(abs);
        }
        offset = abs + 1;
    }
    None
}

#[inline]
fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    find_subslice(haystack, needle).is_some()
}

/// Prepared HTTP or dialog submission generated by `FormSubmitter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionRequest {
    pub action: String,
    pub method: SubmissionMethod,
    pub encoding: FormEncoding,
    pub target: String,
    pub content_type: String,
    pub body: Vec<u8>,
    pub entries: FormDataSet,
    pub dialog_return_value: Option<String>,
}

/// Errors that can abort `FormSubmitter::prepare_submission`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormSubmissionError {
    NotAFormElement,
    ConstraintValidationFailed(Vec<NodeId>),
}

impl fmt::Display for FormSubmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAFormElement => write!(f, "target NodeId is not a <form> element"),
            Self::ConstraintValidationFailed(ids) => {
                write!(f, "form validation failed on {} control(s)", ids.len())
            }
        }
    }
}

impl std::error::Error for FormSubmissionError {}

/// Orchestrates WHATWG HTML §4.10.21 form submission (`action`/`formaction`,
/// `method`/`formmethod`, `enctype`/`formenctype`, `novalidate`/`formnovalidate`,
/// `target`/`formtarget`, constraint validation, entry list construction, and encoding).
#[derive(Debug, Clone, Default)]
pub struct FormSubmitter;

impl FormSubmitter {
    /// Resolves effective submission metadata and builds a `SubmissionRequest` for `form_id`.
    /// Runs constraint validation unless `<form novalidate>` or submitter `formnovalidate` is set.
    pub fn prepare_submission(
        tree: &DomTree,
        form_id: NodeId,
        document_url: &str,
        submitter: SubmitterInfo,
        validator: &mut FormValidator,
        custom_internals: &HashMap<NodeId, ElementInternals>,
        overrides: Option<&ControlRuntimeOverrides>,
    ) -> Result<SubmissionRequest, FormSubmissionError> {
        if !tree
            .tag_name(form_id)
            .is_some_and(|t| t.eq_ignore_ascii_case("form"))
        {
            return Err(FormSubmissionError::NotAFormElement);
        }

        let sub_id = submitter.node_id;
        let form_no_validate = tree.get_attribute(form_id, "novalidate").is_some();
        let sub_no_validate = sub_id
            .and_then(|id| tree.get_attribute(id, "formnovalidate"))
            .is_some();

        if !form_no_validate && !sub_no_validate {
            let result = validator.validate_form(tree, form_id, custom_internals, true);
            if !result.valid {
                let ids = result
                    .invalid_controls
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect();
                return Err(FormSubmissionError::ConstraintValidationFailed(ids));
            }
        }

        let raw_action = sub_id
            .and_then(|id| tree.get_attribute(id, "formaction"))
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                tree.get_attribute(form_id, "action")
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or(document_url);

        let method = sub_id
            .and_then(|id| tree.get_attribute(id, "formmethod"))
            .map(|m| SubmissionMethod::from_attr(Some(m)))
            .unwrap_or_else(|| SubmissionMethod::from_attr(tree.get_attribute(form_id, "method")));

        let encoding = sub_id
            .and_then(|id| tree.get_attribute(id, "formenctype"))
            .map(|e| FormEncoding::from_attr(Some(e)))
            .unwrap_or_else(|| FormEncoding::from_attr(tree.get_attribute(form_id, "enctype")));

        let target = sub_id
            .and_then(|id| tree.get_attribute(id, "formtarget"))
            .or_else(|| tree.get_attribute(form_id, "target"))
            .unwrap_or("_self")
            .to_string();

        let entries = FormDataSet::construct_entry_list(
            tree,
            form_id,
            submitter,
            custom_internals,
            overrides,
        );

        if method == SubmissionMethod::Dialog {
            let return_val = sub_id
                .and_then(|id| tree.get_attribute(id, "value"))
                .map(str::to_string);
            return Ok(SubmissionRequest {
                action: raw_action.to_string(),
                method,
                encoding,
                target,
                content_type: String::new(),
                body: Vec::new(),
                entries,
                dialog_return_value: return_val,
            });
        }

        if method == SubmissionMethod::Get {
            let query = entries.to_url_encoded();
            let base = raw_action.split('#').next().unwrap_or(raw_action);
            let base_no_query = base.split('?').next().unwrap_or(base);
            let final_url = if query.is_empty() {
                base_no_query.to_string()
            } else {
                format!("{base_no_query}?{query}")
            };
            return Ok(SubmissionRequest {
                action: final_url,
                method,
                encoding: FormEncoding::UrlEncoded,
                target,
                content_type: String::new(),
                body: Vec::new(),
                entries,
                dialog_return_value: None,
            });
        }

        let (content_type, body) = match encoding {
            FormEncoding::UrlEncoded => (
                FormEncoding::UrlEncoded.mime_type().to_string(),
                entries.to_url_encoded().into_bytes(),
            ),
            FormEncoding::MultipartFormData => entries.to_multipart_form_data(),
            FormEncoding::TextPlain => (
                FormEncoding::TextPlain.mime_type().to_string(),
                entries.to_text_plain().into_bytes(),
            ),
        };

        Ok(SubmissionRequest {
            action: raw_action.to_string(),
            method,
            encoding,
            target,
            content_type,
            body,
            entries,
            dialog_return_value: None,
        })
    }
}

// ============================================================================
// Section 9: Custom Elements v1 Registry, CEReactions Queue & Slot Engine
// ============================================================================

/// Reserved custom element names forbidden by WHATWG HTML §4.13.2 (SVG/MathML/annotation).
const RESERVED_CUSTOM_ELEMENT_NAMES: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

/// Returns `true` if `name` is one of the 8 reserved names forbidden by WHATWG HTML §4.13.2.
pub fn is_reserved_custom_element_name(name: &str) -> bool {
    RESERVED_CUSTOM_ELEMENT_NAMES.contains(&name)
}

/// Validates a `PotentialCustomElementName` per WHATWG HTML §4.13.2:
/// - Must start with ASCII lowercase `[a-z]`
/// - Must contain at least one ASCII hyphen `'-'`
/// - Remaining chars must all be valid `PCENChar` (no ASCII uppercase)
/// - Must not be one of the 8 reserved SVG/MathML/annotation names.
pub fn is_valid_custom_element_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    if !name.contains('-') {
        return false;
    }
    if !chars.all(is_pcen_char) {
        return false;
    }
    !is_reserved_custom_element_name(name)
}

#[inline]
fn is_pcen_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x2D
            | 0x2E
            | 0x30..=0x39
            | 0x5F
            | 0x61..=0x7A
            | 0xB7
            | 0xC0..=0xD6
            | 0xD8..=0xF6
            | 0xF8..=0x37D
            | 0x37F..=0x1FFF
            | 0x200C..=0x200D
            | 0x203F..=0x2040
            | 0x2070..=0x218F
            | 0x2C00..=0x2FEF
            | 0x3001..=0xD7FF
            | 0xF900..=0xFDCF
            | 0xFDF0..=0xFFFD
            | 0x10000..=0xEFFFF
    )
}

/// Errors raised by `CustomElementRegistry` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomElementError {
    SyntaxError(String),
    NotSupportedError(String),
    NotFoundError(String),
    InvalidStateError(String),
}

impl fmt::Display for CustomElementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SyntaxError(m) => write!(f, "SyntaxError: {m}"),
            Self::NotSupportedError(m) => write!(f, "NotSupportedError: {m}"),
            Self::NotFoundError(m) => write!(f, "NotFoundError: {m}"),
            Self::InvalidStateError(m) => write!(f, "InvalidStateError: {m}"),
        }
    }
}

impl std::error::Error for CustomElementError {}

/// Lifecycle state of an element with respect to Custom Elements v1 (WHATWG HTML §4.13.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CustomElementState {
    #[default]
    Uncustomized,
    Undefined,
    Failed,
    Precustomized,
    Custom,
}

/// Definition registered via `customElements.define(name, constructor, options)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomElementDefinition {
    pub name: String,
    pub local_name: String,
    pub extends: Option<String>,
    pub constructor_id: u64,
    pub observed_attributes: Vec<String>,
    pub form_associated: bool,
    pub disable_internals: bool,
    pub disable_shadow: bool,
    pub has_connected_callback: bool,
    pub has_disconnected_callback: bool,
    pub has_connected_move_callback: bool,
    pub has_adopted_callback: bool,
    pub has_attribute_changed_callback: bool,
    pub has_form_associated_callback: bool,
    pub has_form_disabled_callback: bool,
    pub has_form_reset_callback: bool,
    pub has_form_state_restore_callback: bool,
}

impl CustomElementDefinition {
    /// Creates an autonomous custom element definition (`extends: None`) with standard
    /// lifecycle callbacks enabled.
    pub fn autonomous(name: impl Into<String>, constructor_id: u64) -> Self {
        let name_str = name.into();
        Self {
            local_name: name_str.clone(),
            name: name_str,
            extends: None,
            constructor_id,
            observed_attributes: Vec::new(),
            form_associated: false,
            disable_internals: false,
            disable_shadow: false,
            has_connected_callback: true,
            has_disconnected_callback: true,
            has_connected_move_callback: false,
            has_adopted_callback: true,
            has_attribute_changed_callback: true,
            has_form_associated_callback: false,
            has_form_disabled_callback: false,
            has_form_reset_callback: false,
            has_form_state_restore_callback: false,
        }
    }

    /// Sets `static observedAttributes = [...]`.
    pub fn with_observed_attributes(
        mut self,
        attrs: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.observed_attributes = attrs.into_iter().map(Into::into).collect();
        self
    }

    /// Marks `static formAssociated = true` and enables form-associated lifecycle callbacks.
    pub fn with_form_associated(mut self, form_associated: bool) -> Self {
        self.form_associated = form_associated;
        if form_associated {
            self.has_form_associated_callback = true;
            self.has_form_disabled_callback = true;
            self.has_form_reset_callback = true;
            self.has_form_state_restore_callback = true;
        }
        self
    }

    /// Marks `{ extends: "<built-in>" }` for a customized built-in element.
    pub fn with_extends(mut self, built_in: &str) -> Self {
        let lower = built_in.to_ascii_lowercase();
        self.extends = Some(lower.clone());
        self.local_name = lower;
        self
    }

    /// Disables `attachInternals()` (`static disabledFeatures = ['internals']`).
    pub fn with_disable_internals(mut self, disable: bool) -> Self {
        self.disable_internals = disable;
        self
    }

    /// Disables `attachShadow()` (`static disabledFeatures = ['shadow']`).
    pub fn with_disable_shadow(mut self, disable: bool) -> Self {
        self.disable_shadow = disable;
        self
    }

    /// Returns `true` if `local_name` is in `observedAttributes`.
    pub fn observes_attribute(&self, local_name: &str) -> bool {
        self.observed_attributes.iter().any(|a| a == local_name)
    }
}

/// A queued custom element lifecycle reaction (WHATWG HTML §4.13.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomElementReaction {
    Upgrade {
        element: NodeId,
        definition_name: String,
    },
    Connected {
        element: NodeId,
        definition_name: String,
    },
    Disconnected {
        element: NodeId,
        definition_name: String,
    },
    ConnectedMove {
        element: NodeId,
        definition_name: String,
    },
    Adopted {
        element: NodeId,
        definition_name: String,
        old_document_id: u64,
        new_document_id: u64,
    },
    AttributeChanged {
        element: NodeId,
        definition_name: String,
        local_name: String,
        old_value: Option<String>,
        new_value: Option<String>,
        namespace: Option<String>,
    },
    FormAssociated {
        element: NodeId,
        definition_name: String,
        form: Option<NodeId>,
    },
    FormDisabled {
        element: NodeId,
        definition_name: String,
        disabled: bool,
    },
    FormReset {
        element: NodeId,
        definition_name: String,
    },
    FormStateRestore {
        element: NodeId,
        definition_name: String,
        state: String,
        mode: String,
    },
}

impl CustomElementReaction {
    /// Returns the target `NodeId` of this reaction.
    pub fn element(&self) -> NodeId {
        match self {
            Self::Upgrade { element, .. }
            | Self::Connected { element, .. }
            | Self::Disconnected { element, .. }
            | Self::ConnectedMove { element, .. }
            | Self::Adopted { element, .. }
            | Self::AttributeChanged { element, .. }
            | Self::FormAssociated { element, .. }
            | Self::FormDisabled { element, .. }
            | Self::FormReset { element, .. }
            | Self::FormStateRestore { element, .. } => *element,
        }
    }

    /// Returns the definition name associated with this reaction.
    pub fn definition_name(&self) -> &str {
        match self {
            Self::Upgrade { definition_name, .. }
            | Self::Connected { definition_name, .. }
            | Self::Disconnected { definition_name, .. }
            | Self::ConnectedMove { definition_name, .. }
            | Self::Adopted { definition_name, .. }
            | Self::AttributeChanged { definition_name, .. }
            | Self::FormAssociated { definition_name, .. }
            | Self::FormDisabled { definition_name, .. }
            | Self::FormReset { definition_name, .. }
            | Self::FormStateRestore { definition_name, .. } => definition_name.as_str(),
        }
    }
}

/// WHATWG HTML §4.13.5 Custom Element Reactions Stack & Backup Element Queue.
///
/// Implements the exact two-level spec architecture:
/// - `ce_stack`: stack of element queues for active `[CEReactions]` scopes.
/// - `backup_queue`: fallback element queue flushed at microtask checkpoints when `ce_stack` is empty.
/// - `per_element_queues`: FIFO reaction queue owned by each custom element.
///
/// When invoking an element queue, elements are visited in insertion order and each
/// element's queued reactions are drained in FIFO order.
#[derive(Debug, Clone, Default)]
pub struct ReactionQueue {
    ce_stack: Vec<Vec<NodeId>>,
    backup_queue: Vec<NodeId>,
    processing_backup: bool,
    per_element_queues: HashMap<NodeId, VecDeque<CustomElementReaction>>,
}

impl ReactionQueue {
    /// Creates an empty `ReactionQueue`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enters a `[CEReactions]` scope by pushing a fresh element queue onto the stack.
    pub fn enter_ce_reactions(&mut self) {
        self.ce_stack.push(Vec::new());
    }

    /// Leaves the top `[CEReactions]` scope, popping its element queue and draining
    /// each queued element's reactions in exact WHATWG invocation order.
    pub fn leave_ce_reactions(&mut self) -> Vec<CustomElementReaction> {
        let Some(element_queue) = self.ce_stack.pop() else {
            return Vec::new();
        };
        self.drain_element_queue(&element_queue)
    }

    /// Enqueues a `CustomElementReaction` for `reaction.element()`, adding the element
    /// to the current element queue (top `[CEReactions]` scope or `backup_queue`).
    pub fn enqueue(&mut self, reaction: CustomElementReaction) {
        let el = reaction.element();
        self.per_element_queues
            .entry(el)
            .or_default()
            .push_back(reaction);

        if let Some(top) = self.ce_stack.last_mut() {
            if !top.contains(&el) {
                top.push(el);
            }
        } else {
            if !self.backup_queue.contains(&el) {
                self.backup_queue.push(el);
            }
            self.processing_backup = true;
        }
    }

    /// Returns `true` if the backup element queue has pending microtask reactions.
    pub fn has_backup_reactions(&self) -> bool {
        !self.backup_queue.is_empty()
    }

    /// Returns `true` if a microtask flush for `backup_queue` is currently scheduled.
    pub fn is_processing_backup(&self) -> bool {
        self.processing_backup
    }

    /// Flushes the backup element queue (simulating the microtask checkpoint).
    pub fn drain_backup(&mut self) -> Vec<CustomElementReaction> {
        self.processing_backup = false;
        let eq = std::mem::take(&mut self.backup_queue);
        self.drain_element_queue(&eq)
    }

    /// Drains all reactions across all `[CEReactions]` stack levels (top-down) and the backup queue.
    pub fn drain_all(&mut self) -> Vec<CustomElementReaction> {
        let mut out = Vec::new();
        while let Some(eq) = self.ce_stack.pop() {
            out.extend(self.drain_element_queue(&eq));
        }
        let backup = std::mem::take(&mut self.backup_queue);
        self.processing_backup = false;
        out.extend(self.drain_element_queue(&backup));
        out
    }

    fn drain_element_queue(&mut self, element_queue: &[NodeId]) -> Vec<CustomElementReaction> {
        let mut out = Vec::new();
        for &el in element_queue {
            if let Some(q) = self.per_element_queues.get_mut(&el) {
                out.extend(q.drain(..));
            }
        }
        out
    }

    /// Current nesting depth of `[CEReactions]` scopes.
    pub fn scope_depth(&self) -> usize {
        self.ce_stack.len()
    }

    /// Total number of queued reactions waiting across all elements.
    pub fn pending_count(&self) -> usize {
        self.per_element_queues.values().map(VecDeque::len).sum()
    }
}

/// Custom Elements v1 `CustomElementRegistry` (WHATWG HTML §4.13.4).
#[derive(Debug, Clone, Default)]
pub struct CustomElementRegistry {
    definitions_by_name: HashMap<String, CustomElementDefinition>,
    name_by_constructor: HashMap<u64, String>,
    element_states: HashMap<NodeId, CustomElementState>,
    element_definitions: HashMap<NodeId, String>,
    internals: HashMap<NodeId, ElementInternals>,
    when_defined_waiters: HashMap<String, Vec<u64>>,
    resolved_waiters: VecDeque<(u64, String)>,
    next_waiter_id: u64,
    pub reactions: ReactionQueue,
}

impl CustomElementRegistry {
    /// Creates an empty `CustomElementRegistry`.
    pub fn new() -> Self {
        Self::default()
    }

    /// `customElements.define(name, constructor, options)` (§4.13.4).
    ///
    /// Validates `name`, checks duplicate name/constructor, validates `extends`, updates
    /// `:defined` on `tree`, resolves `whenDefined` waiters, and upgrades all matching
    /// elements in `tree` in strict tree order.
    pub fn define(
        &mut self,
        tree: &mut DomTree,
        def: CustomElementDefinition,
    ) -> Result<(), CustomElementError> {
        if !is_valid_custom_element_name(&def.name) {
            return Err(CustomElementError::SyntaxError(format!(
                "'{}' is not a valid custom element name",
                def.name
            )));
        }
        if self.definitions_by_name.contains_key(&def.name) {
            return Err(CustomElementError::NotSupportedError(format!(
                "custom element '{}' has already been defined",
                def.name
            )));
        }
        if self.name_by_constructor.contains_key(&def.constructor_id) {
            return Err(CustomElementError::NotSupportedError(
                "constructor has already been used to define a custom element".into(),
            ));
        }
        if let Some(ref ext) = def.extends
            && is_valid_custom_element_name(ext)
        {
            return Err(CustomElementError::NotSupportedError(format!(
                "customized built-in cannot extend custom element '{ext}'"
            )));
        }

        let name = def.name.clone();
        self.name_by_constructor
            .insert(def.constructor_id, name.clone());
        self.definitions_by_name.insert(name.clone(), def);
        tree.define_custom_element(&name);

        if let Some(waiters) = self.when_defined_waiters.remove(&name) {
            for wid in waiters {
                self.resolved_waiters.push_back((wid, name.clone()));
            }
        }

        let root = tree.root_id();
        self.upgrade(tree, root);
        Ok(())
    }

    /// `customElements.get(name)`.
    pub fn get(&self, name: &str) -> Option<&CustomElementDefinition> {
        self.definitions_by_name.get(name)
    }

    /// `customElements.getName(constructor)`.
    pub fn get_name(&self, constructor_id: u64) -> Option<&str> {
        self.name_by_constructor
            .get(&constructor_id)
            .map(String::as_str)
    }

    /// `customElements.whenDefined(name)`. Returns `Ok(None)` if already defined, or
    /// `Ok(Some(waiter_id))` if pending.
    pub fn when_defined(&mut self, name: &str) -> Result<Option<u64>, CustomElementError> {
        if !is_valid_custom_element_name(name) {
            return Err(CustomElementError::SyntaxError(format!(
                "'{name}' is not a valid custom element name"
            )));
        }
        if self.definitions_by_name.contains_key(name) {
            return Ok(None);
        }
        self.next_waiter_id += 1;
        let wid = self.next_waiter_id;
        self.when_defined_waiters
            .entry(name.to_string())
            .or_default()
            .push(wid);
        Ok(Some(wid))
    }

    /// Drains resolved `whenDefined(name)` `(waiter_id, name)` pairs.
    pub fn drain_resolved_when_defined(&mut self) -> Vec<(u64, String)> {
        self.resolved_waiters.drain(..).collect()
    }

    /// Returns the `CustomElementState` of `node`.
    pub fn state_of(&self, tree: &DomTree, node: NodeId) -> CustomElementState {
        if let Some(&st) = self.element_states.get(&node) {
            return st;
        }
        if let Some(tag) = tree.tag_name(node)
            && tree.namespace(node) == Some(Namespace::Html)
            && (is_valid_custom_element_name(tag) || tree.get_attribute(node, "is").is_some())
        {
            return CustomElementState::Undefined;
        }
        CustomElementState::Uncustomized
    }

    fn matching_definition_name(&self, tree: &DomTree, node: NodeId) -> Option<String> {
        if tree.namespace(node) != Some(Namespace::Html) {
            return None;
        }
        let tag = tree.tag_name(node)?;
        if let Some(def) = self.definitions_by_name.get(tag)
            && def.extends.is_none()
        {
            return Some(def.name.clone());
        }
        if let Some(is_attr) = tree.get_attribute(node, "is")
            && let Some(def) = self.definitions_by_name.get(is_attr)
            && def.extends.as_deref() == Some(tag)
        {
            return Some(def.name.clone());
        }
        None
    }

    /// `customElements.upgrade(root)` (§4.13.4) — upgrades `root` and its descendants in
    /// strict pre-order tree order, enqueueing `Upgrade`, initial `AttributeChanged`,
    /// `Connected` (if connected), and `FormAssociated` (if inside `<form>`).
    pub fn upgrade(&mut self, tree: &DomTree, root: NodeId) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if tree.node_type(id) == Some(NodeType::Element) {
                self.try_upgrade_element(tree, id);
            }
            for child in tree.children(id).into_iter().rev() {
                stack.push(child);
            }
        }
    }

    /// Attempts to upgrade a single `element` if it matches a registered definition and
    /// is not already `Custom` or `Failed`.
    pub fn try_upgrade_element(&mut self, tree: &DomTree, element: NodeId) -> bool {
        if matches!(
            self.element_states.get(&element),
            Some(CustomElementState::Custom | CustomElementState::Failed)
        ) {
            return false;
        }
        let Some(def_name) = self.matching_definition_name(tree, element) else {
            return false;
        };
        let Some(def) = self.definitions_by_name.get(&def_name).cloned() else {
            return false;
        };

        self.element_states
            .insert(element, CustomElementState::Custom);
        self.element_definitions
            .insert(element, def_name.clone());

        // Per WHATWG HTML §4.13.6:
        // 1. Upgrade reaction (constructor invocation)
        self.reactions.enqueue(CustomElementReaction::Upgrade {
            element,
            definition_name: def_name.clone(),
        });

        // 2. Initial attributeChangedCallback for any present observed attributes
        if def.has_attribute_changed_callback
            && !def.observed_attributes.is_empty()
            && let Some(node) = tree.get_node(element)
            && let NodeData::Element(ref el) = node.data
        {
            for (attr_name, attr_val) in &el.attributes {
                if def.observes_attribute(attr_name) {
                    self.reactions
                        .enqueue(CustomElementReaction::AttributeChanged {
                            element,
                            definition_name: def_name.clone(),
                            local_name: attr_name.clone(),
                            old_value: None,
                            new_value: Some(attr_val.clone()),
                            namespace: None,
                        });
                }
            }
        }

        // 3. connectedCallback if currently connected to document root
        if tree.is_inclusive_ancestor(tree.root_id(), element) && def.has_connected_callback {
            self.reactions.enqueue(CustomElementReaction::Connected {
                element,
                definition_name: def_name.clone(),
            });
        }

        // 4. formAssociatedCallback if form-associated and owned by a `<form>`
        if def.form_associated
            && def.has_form_associated_callback
            && let Some(form_id) = find_custom_element_form_owner(tree, element)
        {
            self.internals
                .entry(element)
                .or_insert_with(|| ElementInternals::new(Some(form_id)))
                .form = Some(form_id);
            self.reactions
                .enqueue(CustomElementReaction::FormAssociated {
                    element,
                    definition_name: def_name,
                    form: Some(form_id),
                });
        }

        true
    }

    /// Marks an element's upgrade as `Failed` (e.g. constructor threw an exception).
    pub fn mark_upgrade_failed(&mut self, element: NodeId) {
        self.element_states
            .insert(element, CustomElementState::Failed);
    }

    /// Notifies the registry that `element` (and its subtree) became connected to the document.
    pub fn notify_connected(&mut self, tree: &DomTree, element: NodeId) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            self.try_upgrade_element(tree, element);
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
        {
            if def.has_connected_callback {
                self.reactions.enqueue(CustomElementReaction::Connected {
                    element,
                    definition_name: def_name.clone(),
                });
            }
            if def.form_associated && def.has_form_associated_callback {
                let form = find_custom_element_form_owner(tree, element);
                let prev_form = self.internals.get(&element).and_then(|i| i.form);
                if form != prev_form || form.is_some() {
                    self.internals.entry(element).or_default().form = form;
                    self.reactions
                        .enqueue(CustomElementReaction::FormAssociated {
                            element,
                            definition_name: def_name,
                            form,
                        });
                }
            }
        }
    }

    /// Notifies the registry that `element` was disconnected from the document.
    pub fn notify_disconnected(&mut self, element: NodeId) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
            && def.has_disconnected_callback
        {
            self.reactions.enqueue(CustomElementReaction::Disconnected {
                element,
                definition_name: def_name,
            });
        }
    }

    /// Notifies the registry that `element` was moved within a connected document (`moveBefore`).
    pub fn notify_connected_move(&mut self, element: NodeId) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
        {
            if def.has_connected_move_callback {
                self.reactions
                    .enqueue(CustomElementReaction::ConnectedMove {
                        element,
                        definition_name: def_name,
                    });
            } else {
                if def.has_disconnected_callback {
                    self.reactions.enqueue(CustomElementReaction::Disconnected {
                        element,
                        definition_name: def_name.clone(),
                    });
                }
                if def.has_connected_callback {
                    self.reactions.enqueue(CustomElementReaction::Connected {
                        element,
                        definition_name: def_name,
                    });
                }
            }
        }
    }

    /// Notifies the registry that `element` was adopted into a new document.
    pub fn notify_adopted(
        &mut self,
        element: NodeId,
        old_document_id: u64,
        new_document_id: u64,
    ) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
            && def.has_adopted_callback
        {
            self.reactions.enqueue(CustomElementReaction::Adopted {
                element,
                definition_name: def_name,
                old_document_id,
                new_document_id,
            });
        }
    }

    /// Notifies the registry that an attribute changed on `element`.
    /// Only enqueues `attributeChangedCallback` if `local_name` is in `observedAttributes`.
    pub fn notify_attribute_changed(
        &mut self,
        element: NodeId,
        local_name: &str,
        old_value: Option<String>,
        new_value: Option<String>,
    ) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
            && def.has_attribute_changed_callback
            && def.observes_attribute(local_name)
        {
            self.reactions
                .enqueue(CustomElementReaction::AttributeChanged {
                    element,
                    definition_name: def_name,
                    local_name: local_name.to_string(),
                    old_value,
                    new_value,
                    namespace: None,
                });
        }
    }

    /// Notifies a form-associated custom element that its effective disabled state changed.
    pub fn notify_form_disabled(&mut self, element: NodeId, disabled: bool) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
            && def.form_associated
            && def.has_form_disabled_callback
        {
            self.reactions.enqueue(CustomElementReaction::FormDisabled {
                element,
                definition_name: def_name,
                disabled,
            });
        }
    }

    /// Notifies a form-associated custom element that its owning `<form>` was reset.
    pub fn notify_form_reset(&mut self, element: NodeId) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
            && def.form_associated
            && def.has_form_reset_callback
        {
            self.reactions.enqueue(CustomElementReaction::FormReset {
                element,
                definition_name: def_name,
            });
        }
    }

    /// Notifies a form-associated custom element to restore its form state (`restore` or `autocomplete`).
    pub fn notify_form_state_restore(&mut self, element: NodeId, state: String, mode: String) {
        if self.element_states.get(&element) != Some(&CustomElementState::Custom) {
            return;
        }
        if let Some(def_name) = self.element_definitions.get(&element).cloned()
            && let Some(def) = self.definitions_by_name.get(&def_name)
            && def.form_associated
            && def.has_form_state_restore_callback
        {
            self.reactions
                .enqueue(CustomElementReaction::FormStateRestore {
                    element,
                    definition_name: def_name,
                    state,
                    mode,
                });
        }
    }

    /// `HTMLElement.prototype.attachInternals()` (§4.13.4).
    pub fn attach_internals(
        &mut self,
        tree: &DomTree,
        element: NodeId,
    ) -> Result<&mut ElementInternals, CustomElementError> {
        if let Some(def_name) = self.element_definitions.get(&element)
            && let Some(def) = self.definitions_by_name.get(def_name)
            && def.disable_internals
        {
            return Err(CustomElementError::NotSupportedError(
                "attachInternals is disabled for this custom element".into(),
            ));
        }
        if self.internals.contains_key(&element) {
            return Err(CustomElementError::NotSupportedError(
                "ElementInternals already attached to this element".into(),
            ));
        }
        let form = find_custom_element_form_owner(tree, element);
        Ok(self
            .internals
            .entry(element)
            .or_insert_with(|| ElementInternals::new(form)))
    }

    /// Returns read-only `ElementInternals` for `element`.
    pub fn internals(&self, element: NodeId) -> Option<&ElementInternals> {
        self.internals.get(&element)
    }

    /// Returns mutable `ElementInternals` for `element`.
    pub fn internals_mut(&mut self, element: NodeId) -> Option<&mut ElementInternals> {
        self.internals.get_mut(&element)
    }

    /// Returns the full `NodeId -> ElementInternals` map for form validation/submission.
    pub fn all_internals(&self) -> &HashMap<NodeId, ElementInternals> {
        &self.internals
    }

    /// Returns `true` if `element` has `disable_shadow` configured on its definition.
    pub fn is_shadow_disabled(&self, element: NodeId) -> bool {
        self.element_definitions
            .get(&element)
            .and_then(|n| self.definitions_by_name.get(n))
            .is_some_and(|d| d.disable_shadow)
    }

    /// Drains all queued reactions from `self.reactions`.
    pub fn drain_reactions(&mut self) -> Vec<CustomElementReaction> {
        self.reactions.drain_all()
    }
}

fn find_custom_element_form_owner(tree: &DomTree, element: NodeId) -> Option<NodeId> {
    if let Some(form_attr) = tree.get_attribute(element, "form") {
        let mut stack = vec![tree.root_id()];
        while let Some(id) = stack.pop() {
            if tree
                .tag_name(id)
                .is_some_and(|t| t.eq_ignore_ascii_case("form"))
                && tree.get_attribute(id, "id") == Some(form_attr)
            {
                return Some(id);
            }
            for c in tree.children(id).into_iter().rev() {
                stack.push(c);
            }
        }
        return None;
    }
    let mut cur = tree.parent(element);
    while let Some(id) = cur {
        if tree
            .tag_name(id)
            .is_some_and(|t| t.eq_ignore_ascii_case("form"))
        {
            return Some(id);
        }
        cur = tree.parent(id);
    }
    None
}

// ============================================================================
// Section 10: Shadow DOM `<slot>` Slotting Engine & Coalesced `slotchange`
// ============================================================================

/// Shadow root slot assignment mode (WHATWG DOM §4.2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShadowSlotMode {
    #[default]
    Named,
    Manual,
}

impl ShadowSlotMode {
    /// Parses `"named"` or `"manual"` ASCII-case-insensitively.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("manual") {
            Some(Self::Manual)
        } else if s.eq_ignore_ascii_case("named") {
            Some(Self::Named)
        } else {
            None
        }
    }
}

/// Shadow root encapsulation mode (`open` or `closed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShadowEncapsulation {
    #[default]
    Open,
    Closed,
}

impl ShadowEncapsulation {
    /// Parses `"open"` or `"closed"` ASCII-case-insensitively.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("open") {
            Some(Self::Open)
        } else if s.eq_ignore_ascii_case("closed") {
            Some(Self::Closed)
        } else {
            None
        }
    }
}

/// Configuration for `SlotAssignmentEngine::attach_shadow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShadowRootConfig {
    pub encapsulation: ShadowEncapsulation,
    pub slot_mode: ShadowSlotMode,
    pub delegates_focus: bool,
    pub clonable: bool,
    pub serializable: bool,
}

impl ShadowRootConfig {
    /// Creates an `open` shadow root config with `Named` slotting.
    pub fn open_named() -> Self {
        Self::default()
    }

    /// Creates an `open` shadow root config with `Manual` slotting (`HTMLSlotElement.assign`).
    pub fn open_manual() -> Self {
        Self {
            slot_mode: ShadowSlotMode::Manual,
            ..Self::default()
        }
    }

    /// Creates a `closed` shadow root config with `Named` slotting.
    pub fn closed_named() -> Self {
        Self {
            encapsulation: ShadowEncapsulation::Closed,
            ..Self::default()
        }
    }
}

/// Attached shadow root state tracked by `SlotAssignmentEngine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowRootInstance {
    pub host: NodeId,
    pub config: ShadowRootConfig,
    pub shadow_children: Vec<NodeId>,
    pub declarative: bool,
}

/// Coalesced `slotchange` event emitted for a `<slot>` whose assigned nodes changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotChangeEvent {
    pub slot: NodeId,
    pub host: NodeId,
    pub assigned_nodes: Vec<NodeId>,
}

/// Errors returned by `SlotAssignmentEngine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotDomError {
    NotSupportedError(String),
    NotFoundError(String),
}

impl fmt::Display for SlotDomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotSupportedError(m) => write!(f, "NotSupportedError: {m}"),
            Self::NotFoundError(m) => write!(f, "NotFoundError: {m}"),
        }
    }
}

impl std::error::Error for SlotDomError {}

const ALLOWED_BUILTIN_SHADOW_HOSTS: &[&str] = &[
    "article", "aside", "blockquote", "body", "div", "footer", "h1", "h2", "h3", "h4", "h5", "h6",
    "header", "main", "nav", "p", "section", "span",
];

/// Full WHATWG DOM §4.2.2 `<slot>` Slotting Engine supporting Named & Manual
/// `HTMLSlotElement.assign()` slotting, `assignedNodes({ flatten })`,
/// `assignedElements({ flatten })`, `assignedSlot`, nested slot forwarding,
/// fallback content resolution, and coalesced `slotchange` events.
#[derive(Debug, Clone, Default)]
pub struct SlotAssignmentEngine {
    roots: HashMap<NodeId, ShadowRootInstance>,
    manual_assignments: HashMap<NodeId, Vec<NodeId>>,
    cached_slot_assignments: HashMap<NodeId, Vec<NodeId>>,
    pending_slotchange_slots: Vec<NodeId>,
}

impl SlotAssignmentEngine {
    /// Creates an empty `SlotAssignmentEngine`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a ShadowRoot to `host` (`Element.attachShadow(init)`).
    pub fn attach_shadow(
        &mut self,
        tree: &mut DomTree,
        host: NodeId,
        config: ShadowRootConfig,
    ) -> Result<&ShadowRootInstance, SlotDomError> {
        let tag = tree
            .tag_name(host)
            .ok_or_else(|| SlotDomError::NotFoundError("host is not an Element".into()))?
            .to_string();
        if tree.namespace(host) != Some(Namespace::Html)
            || (!is_valid_custom_element_name(&tag)
                && !ALLOWED_BUILTIN_SHADOW_HOSTS.contains(&tag.as_str()))
        {
            return Err(SlotDomError::NotSupportedError(format!(
                "element <{tag}> cannot host a shadow root"
            )));
        }
        if self.roots.contains_key(&host) || tree.is_shadow_host(host) {
            return Err(SlotDomError::NotSupportedError(
                "ShadowRoot already attached to host".into(),
            ));
        }

        tree.mark_shadow_host(host);
        self.roots.insert(
            host,
            ShadowRootInstance {
                host,
                config,
                shadow_children: Vec::new(),
                declarative: false,
            },
        );
        Ok(&self.roots[&host])
    }

    /// Inserts a top-level node into `host`'s shadow tree, marking it as a shadow node
    /// and updating slot assignments + coalesced `slotchange` signals.
    pub fn append_shadow_child(
        &mut self,
        tree: &mut DomTree,
        host: NodeId,
        child: NodeId,
    ) -> Result<(), SlotDomError> {
        if !self.roots.contains_key(&host) {
            return Err(SlotDomError::NotFoundError(
                "host does not have an attached ShadowRoot".into(),
            ));
        }
        tree.append_child(host, child)
            .map_err(|e| SlotDomError::NotSupportedError(e.to_string()))?;
        tree.mark_shadow_node(child);
        if let Some(root) = self.roots.get_mut(&host)
            && !root.shadow_children.contains(&child)
        {
            root.shadow_children.push(child);
        }
        self.recompute_host_slots(tree, host);
        Ok(())
    }

    /// Promotes declarative `<template shadowrootmode="open|closed">` elements in `tree`,
    /// returning promoted host `NodeId`s and signaling initial slot assignments.
    pub fn promote_declarative_shadow_dom(&mut self, tree: &mut DomTree) -> Vec<NodeId> {
        let candidates: Vec<(NodeId, ShadowRootConfig)> = tree
            .nodes()
            .filter_map(|id| {
                if !tree
                    .tag_name(id)
                    .is_some_and(|t| t.eq_ignore_ascii_case("template"))
                {
                    return None;
                }
                let mode_str = tree
                    .get_attribute(id, "shadowrootmode")
                    .or_else(|| tree.get_attribute(id, "shadowroot"))?;
                let encapsulation = ShadowEncapsulation::parse(mode_str)?;
                let slot_mode = tree
                    .get_attribute(id, "shadowrootslotassignment")
                    .and_then(ShadowSlotMode::parse)
                    .unwrap_or(ShadowSlotMode::Named);
                Some((
                    id,
                    ShadowRootConfig {
                        encapsulation,
                        slot_mode,
                        delegates_focus: tree.get_attribute(id, "shadowrootdelegatesfocus").is_some(),
                        clonable: tree.get_attribute(id, "shadowrootclonable").is_some(),
                        serializable: tree.get_attribute(id, "shadowrootserializable").is_some(),
                    },
                ))
            })
            .collect();

        let mut attached = Vec::new();
        for (tpl_id, config) in candidates {
            let Some(host_id) = tree.parent(tpl_id) else {
                continue;
            };
            let Some(host_tag) = tree.tag_name(host_id).map(str::to_string) else {
                continue;
            };
            if !is_valid_custom_element_name(&host_tag)
                && !ALLOWED_BUILTIN_SHADOW_HOSTS.contains(&host_tag.as_str())
            {
                continue;
            }
            if self.roots.contains_key(&host_id) || tree.is_shadow_host(host_id) {
                continue;
            }

            let children = tree.children(tpl_id);
            let mut shadow_children = Vec::with_capacity(children.len());
            for child in children {
                if tree.append_child(host_id, child).is_ok() {
                    tree.mark_shadow_node(child);
                    shadow_children.push(child);
                }
            }
            let _ = tree.remove_child(host_id, tpl_id);
            tree.mark_shadow_host(host_id);
            self.roots.insert(
                host_id,
                ShadowRootInstance {
                    host: host_id,
                    config,
                    shadow_children,
                    declarative: true,
                },
            );
            self.recompute_host_slots(tree, host_id);
            attached.push(host_id);
        }
        attached
    }

    /// Returns the public `Element.shadowRoot` (`None` if closed or unattached).
    pub fn shadow_root(&self, host: NodeId) -> Option<&ShadowRootInstance> {
        self.roots
            .get(&host)
            .filter(|r| r.config.encapsulation == ShadowEncapsulation::Open)
    }

    /// Returns the internal `ShadowRootInstance` regardless of open/closed mode.
    pub fn shadow_root_internal(&self, host: NodeId) -> Option<&ShadowRootInstance> {
        self.roots.get(&host)
    }

    /// Implements `HTMLSlotElement.prototype.assign(...nodes)` per WHATWG DOM §4.2.2.4:
    /// - Only operates when the slot's shadow root has `ShadowSlotMode::Manual`.
    /// - Filters `nodes` to valid slottables (`Element` or `Text`).
    /// - Removes each newly assigned node from any prior manual slot in the same shadow root.
    /// - Signals `slotchange` (coalesced) for every slot whose assigned nodes changed.
    pub fn assign_manual(
        &mut self,
        tree: &DomTree,
        slot: NodeId,
        nodes: Vec<NodeId>,
    ) -> Result<(), SlotDomError> {
        if !tree
            .tag_name(slot)
            .is_some_and(|t| t.eq_ignore_ascii_case("slot"))
        {
            return Err(SlotDomError::NotSupportedError(
                "assign() target is not a <slot> element".into(),
            ));
        }
        let host = self.find_shadow_host(tree, slot).ok_or_else(|| {
            SlotDomError::NotFoundError("<slot> is not inside a ShadowRoot".into())
        })?;
        let mode = self
            .roots
            .get(&host)
            .map(|r| r.config.slot_mode)
            .unwrap_or(ShadowSlotMode::Named);
        if mode != ShadowSlotMode::Manual {
            return Err(SlotDomError::NotSupportedError(
                "assign() is only allowed on shadow roots with slotAssignment: 'manual'".into(),
            ));
        }

        // Deduplicate preserving last/first order and keep only Element/Text slottables.
        let mut deduped = Vec::new();
        for n in nodes {
            if matches!(
                tree.node_type(n),
                Some(NodeType::Element | NodeType::Text)
            ) && !deduped.contains(&n)
            {
                deduped.push(n);
            }
        }

        // Unassign these nodes from any other slot in the same shadow root.
        let sibling_slots = self.collect_slots_in_shadow_root(tree, host);
        for &other_slot in &sibling_slots {
            if other_slot != slot
                && let Some(list) = self.manual_assignments.get_mut(&other_slot)
            {
                list.retain(|n| !deduped.contains(n));
            }
        }

        self.manual_assignments.insert(slot, deduped);
        self.recompute_host_slots(tree, host);
        Ok(())
    }

    /// Recomputes slot assignments for all `<slot>` elements inside `host`'s shadow root
    /// and coalesces `slotchange` signals for any `<slot>` whose assigned list changed.
    pub fn recompute_host_slots(&mut self, tree: &DomTree, host: NodeId) {
        let slots = self.collect_slots_in_shadow_root(tree, host);
        for slot in slots {
            let new_assigned = self.compute_direct_assigned_nodes(tree, host, slot);
            let changed = match self.cached_slot_assignments.get(&slot) {
                Some(prev) => prev != &new_assigned,
                None => !new_assigned.is_empty(),
            };
            self.cached_slot_assignments.insert(slot, new_assigned);
            if changed {
                self.signal_slot_change(slot);
            }
        }
    }

    /// Signals that a light DOM mutation occurred on `host` (child added/removed or `slot` attribute changed).
    pub fn notify_host_light_dom_mutated(&mut self, tree: &DomTree, host: NodeId) {
        if self.roots.contains_key(&host) {
            self.recompute_host_slots(tree, host);
        }
    }

    /// Signals a `slotchange` for `slot` without duplicating already-pending signals (coalescing).
    pub fn signal_slot_change(&mut self, slot: NodeId) {
        if !self.pending_slotchange_slots.contains(&slot) {
            self.pending_slotchange_slots.push(slot);
        }
    }

    /// Drains coalesced `slotchange` events in signal order.
    pub fn flush_slotchange_events(&mut self, tree: &DomTree) -> Vec<SlotChangeEvent> {
        let pending = std::mem::take(&mut self.pending_slotchange_slots);
        let mut events = Vec::with_capacity(pending.len());
        for slot in pending {
            if let Some(host) = self.find_shadow_host(tree, slot) {
                let assigned = self.assigned_nodes(tree, slot, false);
                events.push(SlotChangeEvent {
                    slot,
                    host,
                    assigned_nodes: assigned,
                });
            }
        }
        events
    }

    /// Returns `true` if there are coalesced `slotchange` events awaiting delivery.
    pub fn has_pending_slotchanges(&self) -> bool {
        !self.pending_slotchange_slots.is_empty()
    }

    /// Implements `HTMLSlotElement.prototype.assignedNodes({ flatten })` (WHATWG DOM §4.2.2.3).
    pub fn assigned_nodes(&self, tree: &DomTree, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        let mut visited = HashSet::new();
        self.assigned_nodes_inner(tree, slot, flatten, &mut visited)
    }

    fn assigned_nodes_inner(
        &self,
        tree: &DomTree,
        slot: NodeId,
        flatten: bool,
        visited_slots: &mut HashSet<NodeId>,
    ) -> Vec<NodeId> {
        if !visited_slots.insert(slot) {
            return Vec::new();
        }
        if !tree
            .tag_name(slot)
            .is_some_and(|t| t.eq_ignore_ascii_case("slot"))
        {
            return Vec::new();
        }
        let Some(host) = self.find_shadow_host(tree, slot) else {
            return Vec::new();
        };

        let direct = self.compute_direct_assigned_nodes(tree, host, slot);
        if !flatten {
            return direct;
        }

        if direct.is_empty() {
            // Fallback content of `<slot>`: flatten any nested `<slot>` elements inside fallback.
            let mut flattened_fallback = Vec::new();
            for fb in tree.children(slot) {
                if tree
                    .tag_name(fb)
                    .is_some_and(|t| t.eq_ignore_ascii_case("slot"))
                    && self.find_shadow_host(tree, fb).is_some()
                {
                    flattened_fallback.extend(self.assigned_nodes_inner(
                        tree,
                        fb,
                        true,
                        visited_slots,
                    ));
                } else {
                    flattened_fallback.push(fb);
                }
            }
            return flattened_fallback;
        }

        let mut flattened = Vec::new();
        for node in direct {
            if tree
                .tag_name(node)
                .is_some_and(|t| t.eq_ignore_ascii_case("slot"))
                && self.find_shadow_host(tree, node).is_some()
            {
                flattened.extend(self.assigned_nodes_inner(tree, node, true, visited_slots));
            } else {
                flattened.push(node);
            }
        }
        flattened
    }

    /// Implements `HTMLSlotElement.prototype.assignedElements({ flatten })`.
    pub fn assigned_elements(&self, tree: &DomTree, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        self.assigned_nodes(tree, slot, flatten)
            .into_iter()
            .filter(|&id| tree.node_type(id) == Some(NodeType::Element))
            .collect()
    }

    /// Implements `Slottable.assignedSlot` (returns `None` when inside a `closed` shadow root).
    pub fn assigned_slot(&self, tree: &DomTree, slottable: NodeId) -> Option<NodeId> {
        let host = tree.parent(slottable)?;
        if tree.is_shadow_node(slottable) {
            return None;
        }
        let root = self.roots.get(&host)?;
        if root.config.encapsulation == ShadowEncapsulation::Closed {
            return None;
        }
        for slot in self.collect_slots_in_shadow_root(tree, host) {
            let assigned = self.compute_direct_assigned_nodes(tree, host, slot);
            if assigned.contains(&slottable) {
                return Some(slot);
            }
        }
        None
    }

    /// Returns the flat-tree children of `node` (used for layout/paint/event-path composition).
    pub fn flat_tree_children(&self, tree: &DomTree, node: NodeId) -> Vec<NodeId> {
        if let Some(root) = self.roots.get(&node) {
            return root.shadow_children.clone();
        }
        if tree
            .tag_name(node)
            .is_some_and(|t| t.eq_ignore_ascii_case("slot"))
            && self.find_shadow_host(tree, node).is_some()
        {
            return self.assigned_nodes(tree, node, true);
        }
        tree.light_children(node)
    }

    fn compute_direct_assigned_nodes(
        &self,
        tree: &DomTree,
        host: NodeId,
        slot: NodeId,
    ) -> Vec<NodeId> {
        let mode = self
            .roots
            .get(&host)
            .map(|r| r.config.slot_mode)
            .unwrap_or(ShadowSlotMode::Named);

        match mode {
            ShadowSlotMode::Manual => self
                .manual_assignments
                .get(&slot)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|&n| tree.parent(n) == Some(host) && !tree.is_shadow_node(n))
                .collect(),
            ShadowSlotMode::Named => {
                let slot_name = tree.get_attribute(slot, "name").unwrap_or("");
                // Per WHATWG DOM §4.2.2.3 "find a slot": only the FIRST <slot> with a given name
                // in tree order inside the shadow root receives slottables with that name!
                let slots = self.collect_slots_in_shadow_root(tree, host);
                let first_matching = slots.into_iter().find(|&s| {
                    tree.get_attribute(s, "name").unwrap_or("") == slot_name
                });
                if first_matching != Some(slot) {
                    return Vec::new();
                }

                tree.light_children(host)
                    .into_iter()
                    .filter(|&child| match tree.node_type(child) {
                        Some(NodeType::Element) => {
                            tree.get_attribute(child, "slot").unwrap_or("") == slot_name
                        }
                        Some(NodeType::Text) => slot_name.is_empty(),
                        _ => false,
                    })
                    .collect()
            }
        }
    }

    fn collect_slots_in_shadow_root(&self, tree: &DomTree, host: NodeId) -> Vec<NodeId> {
        let mut slots = Vec::new();
        let Some(root) = self.roots.get(&host) else {
            return slots;
        };
        let mut stack: Vec<NodeId> = root.shadow_children.iter().copied().rev().collect();
        while let Some(id) = stack.pop() {
            if tree
                .tag_name(id)
                .is_some_and(|t| t.eq_ignore_ascii_case("slot"))
            {
                slots.push(id);
            }
            // Do not descend into nested shadow hosts' shadow trees (slot belongs to its own shadow root).
            let children = if self.roots.contains_key(&id) {
                tree.light_children(id)
            } else {
                tree.children(id)
            };
            for c in children.into_iter().rev() {
                stack.push(c);
            }
        }
        slots
    }

    fn find_shadow_host(&self, tree: &DomTree, node: NodeId) -> Option<NodeId> {
        let mut cur = node;
        while let Some(parent) = tree.parent(cur) {
            if tree.is_shadow_node(cur) && (tree.is_shadow_host(parent) || self.roots.contains_key(&parent)) {
                return Some(parent);
            }
            cur = parent;
        }
        None
    }
}
