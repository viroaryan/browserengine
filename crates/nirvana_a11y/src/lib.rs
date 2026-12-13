#![forbid(unsafe_code)]
//! Nirvana Accessibility (`nirvana_a11y`):
//! - W3C WAI-ARIA 1.2 role taxonomy, HTML-AAM 1.0 implicit mappings, states & properties, and AccName 1.2 (`aria`)
//! - Accessibility Tree (`AxTree`), sequential Tab focus order, Explore-by-Touch hit-testing,
//!   tree diffing, and Android TalkBack `AccessibilityNodeInfo` JSON export (`tree`)
//! - HTML5 Constraint Validation Engine (`ValidityState`), pure-Rust `pattern` matcher, and
//!   form submission encoders (`forms`).

pub mod aria;
pub mod forms;
pub mod tree;

pub use aria::{
    AccNameResult, AriaAutocomplete, AriaCurrent, AriaHasPopup, AriaInvalid, AriaOrientation,
    AriaRole, AriaSort, AriaStates, LivePoliteness, LiveRelevant, NameSource, RoleCategory,
    TriState, compute_accessible_description, compute_accessible_name, compute_accname_full,
    compute_implicit_role, compute_role, extract_aria_states, is_dom_node_focusable,
    is_node_hidden_for_a11y,
};
pub use forms::{
    FormControl, FormControlKind, FormEnctype, FormEntry, FormFile, FormValidationEntry,
    FormValidationReport, FormValue, InputType, PatternError, SelectOption, ValidityState,
    collect_form_entries, encode_form_payload, encode_multipart_form_data, encode_text_plain,
    encode_url_encoded, is_valid_color, is_valid_email, is_valid_url, matches_html_pattern,
    validate_form,
};
pub use tree::{
    AndroidAccessibilityNodeInfo, AndroidAction, AndroidCollectionInfo, AndroidCollectionItemInfo,
    AndroidRangeInfo, AndroidRect, AxNode, AxNodeId, AxRect, AxTree, AxTreeEvent, AxTreeOptions,
    diff_trees,
};
