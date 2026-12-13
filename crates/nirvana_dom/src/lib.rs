//! DOM tree for Nirvana Browser Engine.
#![forbid(unsafe_code)]

pub mod node;
pub mod range_selection;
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
pub use tree::{DomError, DomTree, ElementState, QuirksMode};
