//! WHATWG HTML parser for Nirvana Browser Engine.
//!
//! Written from scratch against the HTML Living Standard: a complete tokenizer
//! (§13.2.5), the full named character reference table, and the tree construction
//! algorithm with every insertion mode (§13.2.6) plus fragment parsing (§13.4).
#![forbid(unsafe_code)]

pub mod entities;
pub mod entity_table;
pub mod forms_custom_elements;
pub mod lazy_media;
pub mod parallel_preload;
pub mod preload;
pub mod streaming;
pub mod token;
pub mod tokenizer;
pub mod tree_builder;
pub mod xhtml;
pub mod xml_parser;

pub use forms_custom_elements::{
    AcceptRule, ButtonType, ControlKind, ControlPseudoStates, ControlRuntimeOverrides,
    CustomElementDefinition, CustomElementError, CustomElementReaction, CustomElementRegistry,
    CustomElementState, DatalistFilter, DatalistMatch, DatalistMatchKind, DatalistOption,
    DateTimeColorParser, DecimalError, EcmaRegExp, ElementInternals, ExactDecimal, FileInputState,
    FileValidationError, FormDataSet, FormEncoding, FormEntry, FormEntryValue, FormFile,
    FormSubmissionError, FormSubmitter, FormValidationResult, FormValidator, HtmlColor, HtmlDate,
    HtmlDateTimeLocal, HtmlMonth, HtmlTime, HtmlWeek, ImageSubmitCoords, InputConstraintSpec,
    InputType, InternalsFormValue, MultipartParseError, PatternMatchResult, RadioButtonEntry,
    RadioGroupCoordinator, ReactionQueue, RegExpCompileError, SelectControlState,
    SelectOptionItem, ShadowEncapsulation, ShadowRootConfig, ShadowRootInstance, ShadowSlotMode,
    SlotAssignmentEngine, SlotChangeEvent, SlotDomError, StepDirection, StepError,
    SubmissionMethod, SubmissionRequest, SubmitterInfo, UserInteractedTracker, ValidationLocale,
    ValidationMessage, ValidationMessageContext, ValidationReport, ValidityFlag, ValidityState,
    element_validation, is_reserved_custom_element_name, is_valid_custom_element_name, is_valid_whatwg_email,
    is_valid_whatwg_email_list, is_valid_whatwg_url, input_type_has_value_as_number, input_value_as_number,
    input_value_from_number, sanitized_input_value, step_input_value,
};
pub use lazy_media::{best_srcset_candidate, hydrate_lazy_media};
pub use parallel_preload::{
    CanonicalUrl, ColorSchemePreference, ConnectionHint, ConnectionHintKind, CssDiscoveredKind,
    CssDiscoveredResource, CssImportCoordinator, CssImportScanner, CssScannerConfig,
    DiscoverySource, EnqueueOutcome, FirstPaintEvent, FirstPaintStatus, FontFaceMetadata,
    FontFormat, ImageFormatSupport, ImgCandidateInput, MediaOrientation, ParsedUrl, PictureSource,
    PointerType, PreloadPriority, PreloadRequest, PreloadScheduler, PreloadSchedulerConfig,
    PreloadSchedulerStats, ProgressiveLoadConfig, ProgressiveLoadSession, ProgressiveLoadStats,
    ProgressiveStep, ResourceLifecycleState, ScheduledResource, SelectedImageCandidate,
    SelectionPolicy, SelectionReason, SrcsetSelector, ViewportEnvironment, canonicalize_url,
    evaluate_media_query_list, evaluate_sizes_attr, extract_origin, is_fetchable_url,
    is_non_network_url, normalize_dot_segments, parse_absolute_url, parse_css_length_px,
    resolve_url,
};
pub use preload::{PreloadHints, scan_preload_hints};
pub use streaming::{
    CharsetSource, CrossOriginMode, DomPatch, FetchPriority, IncrementalDecoder, PendingScript,
    PreloadResource, PreloadScanner, ResourceKind, ScriptKind, SrcsetCandidate, StepResult,
    StreamingHtmlParser, StreamingParserOptions, StreamingParserStats, StreamingTokenizer,
    TextEncoding, apply_dom_patches, parse_srcset, prescan_meta_charset,
};

pub use token::{DoctypeData, TagData, Token};
pub use tokenizer::Tokenizer;
pub use tree_builder::{ParseOptions, TreeBuilder};
pub use xhtml::{is_xhtml, parse_xhtml_document, unwrap_cdata_sections};
pub use xml_parser::{XmlError, parse_xml_document};

use nirvana_dom::{DomTree, Namespace, NodeId};

/// Parses an HTML document into an arena-backed DOM tree.
pub fn parse_html(html: &str) -> DomTree {
    parse_html_with_options(html, ParseOptions::default()).0
}

/// Parses an HTML document, stopping after roughly `max_nodes` DOM nodes.
///
/// The boolean is `true` when the budget truncated the document, in which case the tree
/// holds a valid prefix of the page and renders as a partial document.
pub fn parse_html_with_limit(html: &str, max_nodes: usize) -> (DomTree, bool) {
    parse_html_with_options(
        html,
        ParseOptions {
            max_nodes,
            ..ParseOptions::default()
        },
    )
}

/// Parses an HTML document with explicit options (scripting flag, node budget).
pub fn parse_html_with_options(html: &str, options: ParseOptions) -> (DomTree, bool) {
    // A byte-order mark belongs to the byte stream, not the document: the decoding step
    // drops it, while the tokenizer itself passes U+FEFF through as text.
    let html = html.strip_prefix('\u{FEFF}').unwrap_or(html);
    TreeBuilder::new(html, options).build()
}

/// Parses `html` as a fragment in the context of an element named `context_tag`
/// (the algorithm behind `innerHTML`). Returns the tree and the synthetic root element
/// whose children are the fragment's nodes.
pub fn parse_fragment(html: &str, context_tag: &str) -> (DomTree, NodeId) {
    TreeBuilder::build_fragment(html, context_tag, ParseOptions::default())
}

/// Fragment parsing with a context element in a given namespace.
pub fn parse_fragment_ns(html: &str, context_tag: &str, context_ns: Namespace) -> (DomTree, NodeId) {
    TreeBuilder::build_fragment_ns(html, context_tag, context_ns, ParseOptions::default())
}
