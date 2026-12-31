//! DOM tree for Nirvana Browser Engine.
#![forbid(unsafe_code)]

pub mod names;
pub mod node;
pub mod range_selection;
pub mod rich_edit_selection;
pub mod tree;

pub use node::{ElementData, Namespace, Node, NodeData, NodeId, NodeType};
pub use range_selection::{
    BoundaryComparison, BoundaryPoint, CustomElementDefinition, CustomElementError,
    CustomElementReaction, CustomElementReactionQueue, CustomElementRegistry, CustomElementState,
    ElementInternals, LiveRangeRegistry, Range, RangeError, Selection, SelectionAlter,
    SelectionDirection, SelectionGranularity, SelectionType, ShadowDomError, ShadowRootInit,
    ShadowRootManager, ShadowRootMode, ShadowRootRecord, SlotAssignmentMode, StaticRange,
    ValidityStateFlags, is_valid_custom_element_name, is_valid_shadow_host_tag,
};
pub use rich_edit_selection::{
    ActiveFormattingState, BaseDirection, BeforeInputPayload, BidiCaretNavigator, BidiClass,
    BidiDomSegment, BidiLineLayout, BidiRun, CaretAffinity, CaretAlter, CaretDirection,
    CaretMoveGranularity, CaretPosition, ClipboardOperationKind, ClipboardPayload,
    ContentEditableMode, DataTransferError, DataTransferFile, DataTransferItem,
    DataTransferItemKind, DataTransferMode, DataTransferStore, DomBoundaryPoint, DomMutationOp,
    DomParser, DomRangeError, DomSerializer, DragDropStateMachine, DragImageSpec, DragPhase,
    DropEffect, EditCommand, EditTransaction, EditorError, EffectAllowed, HtmlSanitizer,
    InlineFormatKind, InputEventRecord, InputType, LiveDomRange, ParseMimeType, ParserError,
    RangeCompareHow, RangeContextualFragment, RangeId, RangeMutationEvent, RangeRegistry,
    RichEditor, SanitizerConfig, SelectionDirection as RichSelectionDirection, SelectionModel,
    SelectionSnapshot, SelectionType as RichSelectionType, SerializeOptions, UndoStack,
    XmlSerializeOptions, XmlSerializer, find_editing_host, normalize_data_transfer_format,
    resolve_content_editable_mode,
};
pub use tree::{CharKind, DomError, DomTree, ElementState, FileData, FormValue, QuirksMode, TopLayerKind};
