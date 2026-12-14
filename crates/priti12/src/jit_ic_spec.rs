//! Phase 6/10: `priti12` JIT Inline Caching, Hidden Classes (Shapes), Escape Analysis,
//! RegExp DFA Fast-Path, Bytecode Cache Codec & OSR Loop Tier-Up (`E-01..E-12`).
//!
//! This module provides the complete speculative optimization substrate for `priti12`:
//! - **`E-01..E-05`**: Transition-tree Hidden Classes (`ShapeTransitionTable`), prototype
//!   chain validity cells, O(1) monomorphic / up-to-4-way polymorphic / megamorphic stub
//!   property & call inline caches (`InlineCacheTable`), and elements-kind specialization
//!   (`ElementKindIc`).
//! - **`E-06`**: Connection-graph Escape Analysis (`EscapeGraph`), fixed-point escape
//!   propagation, Scalar Replacement of Aggregates (`ScalarReplacementPass`), and
//!   deoptimization materialization descriptors (`DeoptObjectDesc`).
//! - **`E-07`**: Linear-time RegExp DFA Fast-Path Compiler (`RegExpDfaCompiler`) using
//!   Thompson NFA -> subset-construction DFA with character equivalence classes and
//!   Boyer-Moore-Horspool literal prefix acceleration, immune to catastrophic ReDoS.
//! - **`E-08`**: Deterministic binary Bytecode Cache Codec (`BytecodeSerializer`,
//!   `BytecodeDeserializer`, `BytecodeCacheBlob`) with SHA-256 source hashing and
//!   IEEE CRC-32 integrity validation for persistence in `DiskResourceCache`.
//! - **`E-09..E-12`**: Speculative Type Profiler (`TypeFeedbackVector`, `ObservedTypes`),
//!   OSR loop entry descriptors (`OsrEntryDescriptor`), and tiered compilation / bailout
//!   controller (`TierUpController`).
//! - **Unified Coordinator**: `PritiJitSpecEngine` wiring all subsystems together.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

// ============================================================================
// SECTION 1: E-01..E-05 — HIDDEN CLASSES (SHAPES) & INLINE CACHES
// ============================================================================

/// Unique identifier for a Hidden Class (Shape) in `ShapeTransitionTable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct ShapeId(pub u32);

impl ShapeId {
    /// The canonical empty root shape with zero properties.
    pub const EMPTY: ShapeId = ShapeId(0);

    /// Returns the raw numeric identifier.
    #[inline]
    pub fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for ShapeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Shape#{}", self.0)
    }
}

/// Unique identifier for a runtime JavaScript object instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct ObjectId(pub u64);

/// Interned property symbol identifier for O(1) key hashing & comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct SymbolId(pub u32);

/// String interner mapping property names to compact `SymbolId` handles.
#[derive(Debug, Clone, Default)]
pub struct StringInterner {
    to_id: HashMap<String, SymbolId>,
    strings: Vec<String>,
}

impl StringInterner {
    /// Creates an empty interner.
    pub fn new() -> Self {
        Self {
            to_id: HashMap::new(),
            strings: Vec::new(),
        }
    }

    /// Interns `s`, returning its canonical `SymbolId`.
    pub fn intern(&mut self, s: &str) -> SymbolId {
        if let Some(&id) = self.to_id.get(s) {
            return id;
        }
        let id = SymbolId(self.strings.len() as u32);
        self.strings.push(s.to_owned());
        self.to_id.insert(s.to_owned(), id);
        id
    }

    /// Looks up an already-interned string without allocating.
    pub fn lookup(&self, s: &str) -> Option<SymbolId> {
        self.to_id.get(s).copied()
    }

    /// Resolves a `SymbolId` back to its string slice.
    pub fn resolve(&self, id: SymbolId) -> Option<&str> {
        self.strings.get(id.0 as usize).map(String::as_str)
    }

    /// Returns the total number of interned symbols.
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    /// Returns `true` if no symbols have been interned.
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
}

/// Runtime value representation used by the speculative IC, escape analysis,
/// and type profiler subsystems.
#[derive(Debug, Clone, PartialEq)]
pub enum JsVal {
    Undefined,
    Null,
    Bool(bool),
    Smi(i32),
    Double(f64),
    Str(String),
    Object(ObjectId),
    Function(u32),
}

impl JsVal {
    /// Returns the specialized field representation required to store this value.
    pub fn field_representation(&self) -> FieldRepresentation {
        match self {
            JsVal::Smi(_) => FieldRepresentation::Smi,
            JsVal::Double(_) => FieldRepresentation::Double,
            JsVal::Object(_) | JsVal::Function(_) | JsVal::Str(_) => {
                FieldRepresentation::HeapObject
            }
            JsVal::Undefined | JsVal::Null | JsVal::Bool(_) => FieldRepresentation::Tagged,
        }
    }

    /// Returns the `ObservedTypes` bitmask corresponding to this runtime value.
    pub fn observed_type(&self) -> ObservedTypes {
        match self {
            JsVal::Undefined => ObservedTypes::UNDEFINED,
            JsVal::Null => ObservedTypes::NULL,
            JsVal::Bool(_) => ObservedTypes::BOOLEAN,
            JsVal::Smi(_) => ObservedTypes::INT32,
            JsVal::Double(_) => ObservedTypes::NUMBER,
            JsVal::Str(_) => ObservedTypes::STRING,
            JsVal::Object(_) => ObservedTypes::OBJECT,
            JsVal::Function(_) => ObservedTypes::FUNCTION,
        }
    }

    /// Returns `true` if the value fits in a `PackedSmi` element array.
    pub fn is_smi(&self) -> bool {
        matches!(self, JsVal::Smi(_))
    }

    /// Returns `true` if the value is a number (Smi or Double).
    pub fn is_number(&self) -> bool {
        matches!(self, JsVal::Smi(_) | JsVal::Double(_))
    }
}

/// Specialized storage representation for an object property slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FieldRepresentation {
    /// Uninitialized / not yet observed.
    None,
    /// 31/32-bit signed small integer.
    Smi,
    /// Unboxed IEEE-754 double-precision floating-point number.
    Double,
    /// Heap-allocated object, string, or function reference.
    HeapObject,
    /// Arbitrary tagged `JsVal`.
    Tagged,
}

impl FieldRepresentation {
    /// Lattice join of two field representations.
    pub fn join(self, other: Self) -> Self {
        use FieldRepresentation::*;
        if self == other {
            return self;
        }
        match (self, other) {
            (None, x) | (x, None) => x,
            (Smi, Double) | (Double, Smi) => Double,
            _ => Tagged,
        }
    }

    /// Returns `true` if `val` can be stored into a slot with this representation
    /// without deprecating the shape.
    pub fn accepts(self, val: &JsVal) -> bool {
        match self {
            FieldRepresentation::None => false,
            FieldRepresentation::Smi => matches!(val, JsVal::Smi(_)),
            FieldRepresentation::Double => matches!(val, JsVal::Smi(_) | JsVal::Double(_)),
            FieldRepresentation::HeapObject => {
                matches!(val, JsVal::Object(_) | JsVal::Function(_) | JsVal::Str(_))
            }
            FieldRepresentation::Tagged => true,
        }
    }
}

/// Property mutability tracking for constant-folding IC loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropertyConstness {
    /// Written once during initialization and never overwritten since.
    Const,
    /// Overwritten after initialization.
    Mutable,
}

/// ECMAScript property descriptor flags packed into a lightweight value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PropertyAttributes {
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
    pub is_accessor: bool,
}

impl PropertyAttributes {
    /// Standard data property (`{ writable: true, enumerable: true, configurable: true }`).
    pub const DATA_DEFAULT: PropertyAttributes = PropertyAttributes {
        writable: true,
        enumerable: true,
        configurable: true,
        is_accessor: false,
    };

    /// Read-only non-configurable constant property.
    pub const READONLY_CONST: PropertyAttributes = PropertyAttributes {
        writable: false,
        enumerable: true,
        configurable: false,
        is_accessor: false,
    };

    /// Non-enumerable method property (typical for prototype methods).
    pub const METHOD: PropertyAttributes = PropertyAttributes {
        writable: true,
        enumerable: false,
        configurable: true,
        is_accessor: false,
    };

    /// Accessor property (`get` / `set`).
    pub const ACCESSOR: PropertyAttributes = PropertyAttributes {
        writable: false,
        enumerable: true,
        configurable: true,
        is_accessor: true,
    };

    /// Packs attributes into a 4-bit bitfield for compact serialization.
    pub fn to_bits(self) -> u8 {
        let mut bits = 0u8;
        if self.writable {
            bits |= 0x01;
        }
        if self.enumerable {
            bits |= 0x02;
        }
        if self.configurable {
            bits |= 0x04;
        }
        if self.is_accessor {
            bits |= 0x08;
        }
        bits
    }

    /// Unpacks attributes from a 4-bit bitfield.
    pub fn from_bits(bits: u8) -> Self {
        Self {
            writable: (bits & 0x01) != 0,
            enumerable: (bits & 0x02) != 0,
            configurable: (bits & 0x04) != 0,
            is_accessor: (bits & 0x08) != 0,
        }
    }
}

impl Default for PropertyAttributes {
    fn default() -> Self {
        Self::DATA_DEFAULT
    }
}

/// Metadata for a single property slot owned by a `ShapeNode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyDescriptor {
    pub key: SymbolId,
    pub key_name: String,
    pub slot_offset: u32,
    pub attrs: PropertyAttributes,
    pub field_rep: FieldRepresentation,
    pub constness: PropertyConstness,
    pub getter_fn: Option<u32>,
    pub setter_fn: Option<u32>,
}

/// Prototype-chain validity cell (`E-01` / `E-02`).
///
/// Whenever an inline cache caches a property lookup that traverses one or more
/// prototype objects, it records the prototype's validity cell ID and generation.
/// Mutating any prototype along the chain increments the cell's generation and
/// flips `valid` to `false`, allowing O(1) guard checks on hot IC loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrototypeValidityCell {
    pub cell_id: u32,
    pub prototype_shape: ShapeId,
    pub valid: bool,
    pub generation: u64,
    pub dependent_ic_sites: Vec<u32>,
}

impl PrototypeValidityCell {
    /// Creates a fresh valid cell for `prototype_shape`.
    pub fn new(cell_id: u32, prototype_shape: ShapeId) -> Self {
        Self {
            cell_id,
            prototype_shape,
            valid: true,
            generation: 1,
            dependent_ic_sites: Vec::new(),
        }
    }

    /// Registers an IC site that depends on this prototype chain remaining intact.
    pub fn register_dependent(&mut self, site_id: u32) {
        if !self.dependent_ic_sites.contains(&site_id) {
            self.dependent_ic_sites.push(site_id);
        }
    }

    /// Invalidates the cell, increments its generation, and drains dependent IC sites.
    pub fn invalidate(&mut self) -> Vec<u32> {
        self.valid = false;
        self.generation = self.generation.saturating_add(1);
        std::mem::take(&mut self.dependent_ic_sites)
    }

    /// Re-arms the cell after a fresh validity epoch begins.
    pub fn revalidate(&mut self) {
        self.valid = true;
    }
}

/// Key for a forward edge in the shape transition tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransitionEdgeKey {
    pub symbol: SymbolId,
    pub attrs: PropertyAttributes,
    pub field_rep: FieldRepresentation,
}

/// A single node in the Hidden Class (Shape) transition tree.
#[derive(Debug, Clone)]
pub struct ShapeNode {
    pub id: ShapeId,
    pub parent: Option<ShapeId>,
    pub added_property: Option<PropertyDescriptor>,
    /// Full property lookup table for O(1) metadata resolution on this shape.
    pub properties: HashMap<SymbolId, PropertyDescriptor>,
    /// Ordered list of property keys in insertion order (for `Object.keys` / cloning).
    pub property_order: Vec<SymbolId>,
    /// Number of fast property slots currently allocated in this shape.
    pub slot_count: u32,
    /// Number of slots stored inline inside the object header before overflowing.
    pub in_object_capacity: u32,
    /// True if this shape has transitioned to dictionary (hash-table) mode.
    pub is_dictionary: bool,
    /// True if this shape is used as a prototype object.
    pub is_prototype: bool,
    /// Optional prototype shape for prototype-chain lookups.
    pub prototype_shape: Option<ShapeId>,
    /// Associated validity cell ID when `is_prototype` is true or linked to a prototype.
    pub validity_cell_id: Option<u32>,
    /// Depth from `ShapeId::EMPTY` in the transition tree.
    pub tree_depth: u32,
    /// Whether this shape was deprecated due to a field representation generalization.
    pub deprecated: bool,
    /// Replacement shape when `deprecated == true`.
    pub deprecated_replacement: Option<ShapeId>,
    /// Forward transition edges to child shapes.
    pub transitions: HashMap<TransitionEdgeKey, ShapeId>,
}

impl ShapeNode {
    /// Looks up an own property descriptor by `SymbolId`.
    #[inline]
    pub fn lookup_own(&self, sym: SymbolId) -> Option<&PropertyDescriptor> {
        self.properties.get(&sym)
    }

    /// Returns `true` if `slot_offset` lives in the inline object body.
    #[inline]
    pub fn is_in_object_slot(&self, slot_offset: u32) -> bool {
        slot_offset < self.in_object_capacity
    }

    /// Returns the number of out-of-object overflow slots required.
    #[inline]
    pub fn out_of_object_slots(&self) -> u32 {
        self.slot_count.saturating_sub(self.in_object_capacity)
    }
}

/// Result of resolving a property across a shape's own properties and prototype chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyLookupResult {
    pub holder_shape: ShapeId,
    pub slot_offset: u32,
    pub is_in_object: bool,
    pub is_own: bool,
    pub prototype_depth: u32,
    pub attrs: PropertyAttributes,
    pub field_rep: FieldRepresentation,
    pub constness: PropertyConstness,
    pub validity_cell_id: Option<u32>,
    pub validity_generation: u64,
}

/// Telemetry counters for `ShapeTransitionTable`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShapeTableStats {
    pub total_shapes: usize,
    pub transition_hits: u64,
    pub transition_misses: u64,
    pub dictionary_conversions: u64,
    pub prototype_invalidations: u64,
    pub field_rep_deprecations: u64,
    pub max_tree_depth: u32,
}

/// Default inline property capacity for fast-mode JS objects.
pub const DEFAULT_IN_OBJECT_CAPACITY: u32 = 8;

/// Maximum fast-mode properties before automatically converting to dictionary mode.
pub const MAX_FAST_PROPERTIES: u32 = 64;

/// Hidden Class (Shape) transition tree manager (`E-01`, `E-02`).
#[derive(Debug, Clone)]
pub struct ShapeTransitionTable {
    interner: StringInterner,
    shapes: Vec<ShapeNode>,
    validity_cells: Vec<PrototypeValidityCell>,
    proto_to_cell: HashMap<ShapeId, u32>,
    stats: ShapeTableStats,
}

impl ShapeTransitionTable {
    /// Creates a new transition table initialized with `ShapeId::EMPTY`.
    pub fn new() -> Self {
        let root = ShapeNode {
            id: ShapeId::EMPTY,
            parent: None,
            added_property: None,
            properties: HashMap::new(),
            property_order: Vec::new(),
            slot_count: 0,
            in_object_capacity: DEFAULT_IN_OBJECT_CAPACITY,
            is_dictionary: false,
            is_prototype: false,
            prototype_shape: None,
            validity_cell_id: None,
            tree_depth: 0,
            deprecated: false,
            deprecated_replacement: None,
            transitions: HashMap::new(),
        };
        let mut table = Self {
            interner: StringInterner::new(),
            shapes: vec![root],
            validity_cells: Vec::new(),
            proto_to_cell: HashMap::new(),
            stats: ShapeTableStats::default(),
        };
        table.stats.total_shapes = 1;
        table
    }

    /// Interns a property name and returns its `SymbolId`.
    pub fn intern_key(&mut self, key: &str) -> SymbolId {
        self.interner.intern(key)
    }

    /// Looks up a previously interned key without mutating the interner.
    pub fn lookup_key(&self, key: &str) -> Option<SymbolId> {
        self.interner.lookup(key)
    }

    /// Resolves a `SymbolId` to its string slice.
    pub fn resolve_key(&self, sym: SymbolId) -> Option<&str> {
        self.interner.resolve(sym)
    }

    /// Returns a reference to the `ShapeNode` for `id`.
    #[inline]
    pub fn get_shape(&self, id: ShapeId) -> Option<&ShapeNode> {
        self.shapes.get(id.0 as usize)
    }

    /// Returns a mutable reference to the `ShapeNode` for `id`.
    #[inline]
    pub fn get_shape_mut(&mut self, id: ShapeId) -> Option<&mut ShapeNode> {
        self.shapes.get_mut(id.0 as usize)
    }

    /// Creates a new root shape with a specified prototype shape and inline capacity.
    pub fn create_root_with_prototype(
        &mut self,
        prototype_shape: Option<ShapeId>,
        in_object_capacity: u32,
        is_prototype: bool,
    ) -> ShapeId {
        let id = ShapeId(self.shapes.len() as u32);
        let validity_cell_id = prototype_shape.map(|ps| self.prototype_chain_validity_cell(ps));
        let node = ShapeNode {
            id,
            parent: None,
            added_property: None,
            properties: HashMap::new(),
            property_order: Vec::new(),
            slot_count: 0,
            in_object_capacity,
            is_dictionary: false,
            is_prototype,
            prototype_shape,
            validity_cell_id,
            tree_depth: 0,
            deprecated: false,
            deprecated_replacement: None,
            transitions: HashMap::new(),
        };
        self.shapes.push(node);
        self.stats.total_shapes = self.shapes.len();
        if is_prototype {
            let _ = self.prototype_chain_validity_cell(id);
        }
        id
    }

    /// Adds a property transition from `from` shape (`E-01`).
    ///
    /// Reuses an existing transition edge if one already exists for `(key, attrs, Tagged)`.
    /// Automatically falls back to dictionary mode if `from` is already a dictionary or
    /// exceeds `MAX_FAST_PROPERTIES`.
    pub fn add_property_transition(
        &mut self,
        from: ShapeId,
        key: &str,
        attrs: PropertyAttributes,
    ) -> ShapeId {
        self.add_property_transition_with_rep(from, key, attrs, FieldRepresentation::Tagged)
    }

    /// Adds a property transition with an explicit initial `FieldRepresentation`.
    pub fn add_property_transition_with_rep(
        &mut self,
        from: ShapeId,
        key: &str,
        attrs: PropertyAttributes,
        field_rep: FieldRepresentation,
    ) -> ShapeId {
        let sym = self.interner.intern(key);
        let edge_key = TransitionEdgeKey {
            symbol: sym,
            attrs,
            field_rep,
        };

        let (is_dict, already_has, existing_child, slot_count, in_obj_cap, proto_shape, is_proto, depth) = {
            let node = match self.shapes.get(from.0 as usize) {
                Some(n) => n,
                None => return ShapeId::EMPTY,
            };
            (
                node.is_dictionary,
                node.properties.contains_key(&sym),
                node.transitions.get(&edge_key).copied(),
                node.slot_count,
                node.in_object_capacity,
                node.prototype_shape,
                node.is_prototype,
                node.tree_depth,
            )
        };

        if is_dict || already_has {
            return from;
        }

        if let Some(child_id) = existing_child {
            self.stats.transition_hits += 1;
            return child_id;
        }

        self.stats.transition_misses += 1;

        if slot_count >= MAX_FAST_PROPERTIES {
            return self.convert_to_dictionary(from);
        }

        let new_id = ShapeId(self.shapes.len() as u32);
        let desc = PropertyDescriptor {
            key: sym,
            key_name: key.to_owned(),
            slot_offset: slot_count,
            attrs,
            field_rep,
            constness: PropertyConstness::Const,
            getter_fn: None,
            setter_fn: None,
        };

        let mut new_props = self.shapes[from.0 as usize].properties.clone();
        new_props.insert(sym, desc.clone());
        let mut new_order = self.shapes[from.0 as usize].property_order.clone();
        new_order.push(sym);

        let validity_cell_id = self.shapes[from.0 as usize].validity_cell_id;
        let new_depth = depth + 1;
        if new_depth > self.stats.max_tree_depth {
            self.stats.max_tree_depth = new_depth;
        }

        let new_node = ShapeNode {
            id: new_id,
            parent: Some(from),
            added_property: Some(desc),
            properties: new_props,
            property_order: new_order,
            slot_count: slot_count + 1,
            in_object_capacity: in_obj_cap,
            is_dictionary: false,
            is_prototype: is_proto,
            prototype_shape: proto_shape,
            validity_cell_id,
            tree_depth: new_depth,
            deprecated: false,
            deprecated_replacement: None,
            transitions: HashMap::new(),
        };

        self.shapes.push(new_node);
        self.shapes[from.0 as usize]
            .transitions
            .insert(edge_key, new_id);
        self.stats.total_shapes = self.shapes.len();

        if is_proto {
            let _ = self.invalidate_prototype_chain(from);
        }

        new_id
    }

    /// Deletes a property from `from` shape, transitioning to a dictionary-mode shape
    /// unless `key` is the most recently added leaf property (which rolls back to parent).
    pub fn delete_property_to_dictionary(&mut self, from: ShapeId, key: &str) -> ShapeId {
        let sym = self.interner.intern(key);
        let (is_dict, is_last_added, parent, is_proto) = {
            let node = match self.shapes.get(from.0 as usize) {
                Some(n) => n,
                None => return ShapeId::EMPTY,
            };
            let is_last = node
                .added_property
                .as_ref()
                .map(|d| d.key == sym)
                .unwrap_or(false);
            (node.is_dictionary, is_last, node.parent, node.is_prototype)
        };

        if is_proto {
            let _ = self.invalidate_prototype_chain(from);
        }

        if is_dict {
            // Already dictionary mode: remove property metadata if tracked.
            if let Some(node) = self.shapes.get_mut(from.0 as usize) {
                node.properties.remove(&sym);
                node.property_order.retain(|&s| s != sym);
            }
            return from;
        }

        // Fast rollback when deleting the last added property on a non-prototype leaf.
        if is_last_added && !is_proto {
            if let Some(parent_id) = parent {
                return parent_id;
            }
        }

        let dict_id = self.convert_to_dictionary(from);
        if let Some(node) = self.shapes.get_mut(dict_id.0 as usize) {
            node.properties.remove(&sym);
            node.property_order.retain(|&s| s != sym);
        }
        dict_id
    }

    /// Converts a fast-mode shape into a standalone dictionary-mode shape.
    pub fn convert_to_dictionary(&mut self, from: ShapeId) -> ShapeId {
        let base = match self.shapes.get(from.0 as usize) {
            Some(n) => n.clone(),
            None => return ShapeId::EMPTY,
        };
        if base.is_dictionary {
            return from;
        }
        let new_id = ShapeId(self.shapes.len() as u32);
        let dict_node = ShapeNode {
            id: new_id,
            parent: Some(from),
            added_property: None,
            properties: base.properties,
            property_order: base.property_order,
            slot_count: 0,
            in_object_capacity: 0,
            is_dictionary: true,
            is_prototype: base.is_prototype,
            prototype_shape: base.prototype_shape,
            validity_cell_id: base.validity_cell_id,
            tree_depth: base.tree_depth + 1,
            deprecated: false,
            deprecated_replacement: None,
            transitions: HashMap::new(),
        };
        self.shapes.push(dict_node);
        self.stats.total_shapes = self.shapes.len();
        self.stats.dictionary_conversions += 1;
        new_id
    }

    /// Generalizes a property's `FieldRepresentation`, deprecating the old shape and
    /// creating a migrated replacement shape with the widened representation.
    pub fn deprecate_and_widen_field_rep(
        &mut self,
        shape_id: ShapeId,
        key: &str,
        observed_rep: FieldRepresentation,
    ) -> ShapeId {
        let sym = self.interner.intern(key);
        let (existing_rep, already_replacement) = {
            let node = match self.shapes.get(shape_id.0 as usize) {
                Some(n) => n,
                None => return ShapeId::EMPTY,
            };
            if node.deprecated {
                if let Some(rep_id) = node.deprecated_replacement {
                    return rep_id;
                }
            }
            match node.properties.get(&sym) {
                Some(desc) => (desc.field_rep, node.deprecated_replacement),
                None => return shape_id,
            }
        };

        let joined = existing_rep.join(observed_rep);
        if joined == existing_rep {
            return already_replacement.unwrap_or(shape_id);
        }

        let mut cloned = self.shapes[shape_id.0 as usize].clone();
        let new_id = ShapeId(self.shapes.len() as u32);
        cloned.id = new_id;
        cloned.deprecated = false;
        cloned.deprecated_replacement = None;
        cloned.transitions.clear();
        if let Some(desc) = cloned.properties.get_mut(&sym) {
            desc.field_rep = joined;
            desc.constness = PropertyConstness::Mutable;
        }
        if let Some(ref mut added) = cloned.added_property {
            if added.key == sym {
                added.field_rep = joined;
                added.constness = PropertyConstness::Mutable;
            }
        }

        self.shapes.push(cloned);
        self.shapes[shape_id.0 as usize].deprecated = true;
        self.shapes[shape_id.0 as usize].deprecated_replacement = Some(new_id);
        self.stats.total_shapes = self.shapes.len();
        self.stats.field_rep_deprecations += 1;
        new_id
    }

    /// Marks a property on `shape_id` as mutable (no longer constant-foldable).
    pub fn mark_property_mutable(&mut self, shape_id: ShapeId, key: &str) {
        if let Some(sym) = self.interner.lookup(key) {
            if let Some(node) = self.shapes.get_mut(shape_id.0 as usize) {
                if let Some(desc) = node.properties.get_mut(&sym) {
                    desc.constness = PropertyConstness::Mutable;
                }
            }
        }
    }

    /// Returns or allocates the prototype-chain validity cell for `proto_shape` (`E-02`).
    pub fn prototype_chain_validity_cell(&mut self, proto_shape: ShapeId) -> u32 {
        if let Some(&cell_id) = self.proto_to_cell.get(&proto_shape) {
            return cell_id;
        }
        let cell_id = self.validity_cells.len() as u32;
        let cell = PrototypeValidityCell::new(cell_id, proto_shape);
        self.validity_cells.push(cell);
        self.proto_to_cell.insert(proto_shape, cell_id);
        if let Some(node) = self.shapes.get_mut(proto_shape.0 as usize) {
            node.is_prototype = true;
            node.validity_cell_id = Some(cell_id);
        }
        cell_id
    }

    /// Returns a reference to a `PrototypeValidityCell`.
    #[inline]
    pub fn get_validity_cell(&self, cell_id: u32) -> Option<&PrototypeValidityCell> {
        self.validity_cells.get(cell_id as usize)
    }

    /// Registers an IC site as dependent on `cell_id`.
    pub fn register_ic_validity_dependency(&mut self, cell_id: u32, site_id: u32) {
        if let Some(cell) = self.validity_cells.get_mut(cell_id as usize) {
            cell.register_dependent(site_id);
        }
    }

    /// Invalidates the prototype chain rooted at `proto_shape`, returning all dependent
    /// IC site IDs that must be cleared or deoptimized.
    pub fn invalidate_prototype_chain(&mut self, proto_shape: ShapeId) -> Vec<u32> {
        let mut invalidated_sites = Vec::new();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        queue.push_back(proto_shape);
        visited.insert(proto_shape);

        while let Some(cur) = queue.pop_front() {
            if let Some(&cell_id) = self.proto_to_cell.get(&cur) {
                if let Some(cell) = self.validity_cells.get_mut(cell_id as usize) {
                    let sites = cell.invalidate();
                    invalidated_sites.extend(sites);
                    self.stats.prototype_invalidations += 1;
                }
            }
            // Any shape whose prototype_shape is `cur` also becomes transitively invalidated.
            for node in &self.shapes {
                if node.prototype_shape == Some(cur) && visited.insert(node.id) {
                    queue.push_back(node.id);
                }
            }
        }
        invalidated_sites
    }

    /// Resolves `key` starting at `shape_id`, walking up `prototype_shape` links if needed.
    pub fn lookup_property_in_chain(
        &self,
        shape_id: ShapeId,
        key: &str,
    ) -> Option<PropertyLookupResult> {
        let sym = self.interner.lookup(key)?;
        let mut cur = shape_id;
        let mut depth = 0u32;
        let mut guard_cell: Option<u32> = None;
        let mut guard_gen: u64 = 0;

        // Guard against accidental cycles in prototype metadata.
        while depth < 64 {
            let node = self.shapes.get(cur.0 as usize)?;
            if depth > 0 && guard_cell.is_none() {
                if let Some(cid) = node.validity_cell_id {
                    if let Some(cell) = self.validity_cells.get(cid as usize) {
                        guard_cell = Some(cid);
                        guard_gen = cell.generation;
                    }
                }
            }
            if let Some(desc) = node.lookup_own(sym) {
                return Some(PropertyLookupResult {
                    holder_shape: cur,
                    slot_offset: desc.slot_offset,
                    is_in_object: node.is_in_object_slot(desc.slot_offset),
                    is_own: depth == 0,
                    prototype_depth: depth,
                    attrs: desc.attrs,
                    field_rep: desc.field_rep,
                    constness: desc.constness,
                    validity_cell_id: if depth == 0 { None } else { guard_cell },
                    validity_generation: if depth == 0 { 0 } else { guard_gen },
                });
            }
            match node.prototype_shape {
                Some(proto) => {
                    cur = proto;
                    depth += 1;
                }
                None => return None,
            }
        }
        None
    }

    /// Returns the lineage of shapes from `ShapeId::EMPTY` (or root) down to `shape_id`.
    pub fn shape_lineage(&self, shape_id: ShapeId) -> Vec<ShapeId> {
        let mut chain = Vec::new();
        let mut cur = Some(shape_id);
        let mut guard = 0usize;
        while let Some(id) = cur {
            if guard > 256 {
                break;
            }
            guard += 1;
            chain.push(id);
            cur = self.shapes.get(id.0 as usize).and_then(|n| n.parent);
        }
        chain.reverse();
        chain
    }

    /// Computes the lowest common ancestor shape of `a` and `b`.
    pub fn common_ancestor(&self, a: ShapeId, b: ShapeId) -> ShapeId {
        let chain_a = self.shape_lineage(a);
        let chain_b = self.shape_lineage(b);
        let mut lca = ShapeId::EMPTY;
        for (sa, sb) in chain_a.iter().zip(chain_b.iter()) {
            if sa == sb {
                lca = *sa;
            } else {
                break;
            }
        }
        lca
    }

    /// Returns transition table telemetry counters.
    pub fn stats(&self) -> &ShapeTableStats {
        &self.stats
    }
}

impl Default for ShapeTransitionTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Elements-kind specialization lattice (`E-05`).
///
/// Mirrors V8's monotonic elements-kind lattice:
/// `PackedSmi -> PackedDouble -> PackedElements -> HoleyElements -> Dictionary`
/// with intermediate holey variants `HoleySmi` and `HoleyDouble`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ElementKind {
    PackedSmi,
    PackedDouble,
    PackedElements,
    HoleySmi,
    HoleyDouble,
    HoleyElements,
    Dictionary,
}

impl ElementKind {
    /// Returns `true` if this kind has no holes in `[0..length)`.
    #[inline]
    pub fn is_packed(self) -> bool {
        matches!(
            self,
            ElementKind::PackedSmi | ElementKind::PackedDouble | ElementKind::PackedElements
        )
    }

    /// Returns `true` if this kind may contain holes requiring hole-check guards.
    #[inline]
    pub fn is_holey(self) -> bool {
        matches!(
            self,
            ElementKind::HoleySmi | ElementKind::HoleyDouble | ElementKind::HoleyElements
        )
    }

    /// Returns `true` if elements are stored in a sparse dictionary map.
    #[inline]
    pub fn is_dictionary(self) -> bool {
        matches!(self, ElementKind::Dictionary)
    }

    /// Converts a packed kind to its corresponding holey kind.
    pub fn to_holey(self) -> Self {
        match self {
            ElementKind::PackedSmi => ElementKind::HoleySmi,
            ElementKind::PackedDouble => ElementKind::HoleyDouble,
            ElementKind::PackedElements => ElementKind::HoleyElements,
            other => other,
        }
    }

    /// Computes the least upper bound (join) of two element kinds on the lattice.
    pub fn join(self, other: Self) -> Self {
        use ElementKind::*;
        if self == other {
            return self;
        }
        if self == Dictionary || other == Dictionary {
            return Dictionary;
        }
        let holey = self.is_holey() || other.is_holey();
        let rank = |k: ElementKind| -> u8 {
            match k {
                PackedSmi | HoleySmi => 0,
                PackedDouble | HoleyDouble => 1,
                PackedElements | HoleyElements => 2,
                Dictionary => 3,
            }
        };
        let max_rank = rank(self).max(rank(other));
        match (max_rank, holey) {
            (0, false) => PackedSmi,
            (0, true) => HoleySmi,
            (1, false) => PackedDouble,
            (1, true) => HoleyDouble,
            (2, false) => PackedElements,
            (2, true) => HoleyElements,
            _ => Dictionary,
        }
    }

    /// Returns the element kind required after storing `val` into an array of `self` kind.
    pub fn transition_for_store(self, val: &JsVal, creates_hole: bool) -> Self {
        let val_kind = match val {
            JsVal::Smi(_) => ElementKind::PackedSmi,
            JsVal::Double(_) => ElementKind::PackedDouble,
            _ => ElementKind::PackedElements,
        };
        let joined = self.join(val_kind);
        if creates_hole {
            joined.to_holey()
        } else {
            joined
        }
    }

    /// Encodes `ElementKind` to a compact byte for bytecode cache serialization.
    pub fn to_u8(self) -> u8 {
        match self {
            ElementKind::PackedSmi => 0,
            ElementKind::PackedDouble => 1,
            ElementKind::PackedElements => 2,
            ElementKind::HoleySmi => 3,
            ElementKind::HoleyDouble => 4,
            ElementKind::HoleyElements => 5,
            ElementKind::Dictionary => 6,
        }
    }

    /// Decodes `ElementKind` from a serialized byte.
    pub fn from_u8(b: u8) -> Option<Self> {
        match b {
            0 => Some(ElementKind::PackedSmi),
            1 => Some(ElementKind::PackedDouble),
            2 => Some(ElementKind::PackedElements),
            3 => Some(ElementKind::HoleySmi),
            4 => Some(ElementKind::HoleyDouble),
            5 => Some(ElementKind::HoleyElements),
            6 => Some(ElementKind::Dictionary),
            _ => None,
        }
    }
}

/// Runtime object instance backed by a Hidden Class (`ShapeId`), inline property slots,
/// overflow property slots, dictionary fallback storage, and specialized element storage.
#[derive(Debug, Clone)]
pub struct JsObjectInstance {
    pub id: ObjectId,
    pub shape: ShapeId,
    pub in_object_slots: Vec<JsVal>,
    pub out_of_object_slots: Vec<JsVal>,
    pub dictionary_props: HashMap<SymbolId, JsVal>,
    pub element_kind: ElementKind,
    pub dense_elements: Vec<Option<JsVal>>,
    pub sparse_elements: BTreeMap<u32, JsVal>,
}

impl JsObjectInstance {
    /// Creates a new empty object with `ShapeId::EMPTY`.
    pub fn new(id: ObjectId, shape: ShapeId, in_object_capacity: u32) -> Self {
        Self {
            id,
            shape,
            in_object_slots: vec![JsVal::Undefined; in_object_capacity as usize],
            out_of_object_slots: Vec::new(),
            dictionary_props: HashMap::new(),
            element_kind: ElementKind::PackedSmi,
            dense_elements: Vec::new(),
            sparse_elements: BTreeMap::new(),
        }
    }

    /// Reads a fast-mode slot at `slot_offset` in O(1) time.
    #[inline]
    pub fn read_slot(&self, slot_offset: u32, is_in_object: bool) -> Option<&JsVal> {
        if is_in_object {
            self.in_object_slots.get(slot_offset as usize)
        } else {
            let idx = (slot_offset as usize).saturating_sub(self.in_object_slots.len());
            self.out_of_object_slots.get(idx)
        }
    }

    /// Writes a fast-mode slot at `slot_offset` in O(1) time, growing overflow storage if needed.
    pub fn write_slot(&mut self, slot_offset: u32, is_in_object: bool, val: JsVal) {
        if is_in_object {
            let idx = slot_offset as usize;
            if idx >= self.in_object_slots.len() {
                self.in_object_slots.resize(idx + 1, JsVal::Undefined);
            }
            self.in_object_slots[idx] = val;
        } else {
            let idx = (slot_offset as usize).saturating_sub(self.in_object_slots.len());
            if idx >= self.out_of_object_slots.len() {
                self.out_of_object_slots.resize(idx + 1, JsVal::Undefined);
            }
            self.out_of_object_slots[idx] = val;
        }
    }

    /// Migrates all fast-mode slots into `dictionary_props` when switching to dictionary mode.
    pub fn migrate_to_dictionary(&mut self, shape_node: &ShapeNode) {
        for (&sym, desc) in &shape_node.properties {
            let is_in = shape_node.is_in_object_slot(desc.slot_offset);
            if let Some(val) = self.read_slot(desc.slot_offset, is_in).cloned() {
                self.dictionary_props.insert(sym, val);
            }
        }
        self.in_object_slots.clear();
        self.out_of_object_slots.clear();
    }

    /// Stores an indexed element, transitioning `element_kind` along the elements lattice.
    pub fn set_element(&mut self, index: u32, val: JsVal) {
        const SPARSE_THRESHOLD: usize = 1024;
        if self.element_kind == ElementKind::Dictionary {
            self.sparse_elements.insert(index, val);
            return;
        }
        let idx = index as usize;
        if idx > self.dense_elements.len().saturating_add(SPARSE_THRESHOLD) {
            // Convert to sparse dictionary elements.
            for (i, slot) in self.dense_elements.drain(..).enumerate() {
                if let Some(v) = slot {
                    self.sparse_elements.insert(i as u32, v);
                }
            }
            self.element_kind = ElementKind::Dictionary;
            self.sparse_elements.insert(index, val);
            return;
        }
        let creates_hole = idx > self.dense_elements.len();
        self.element_kind = self.element_kind.transition_for_store(&val, creates_hole);
        if idx >= self.dense_elements.len() {
            self.dense_elements.resize(idx + 1, None);
        }
        self.dense_elements[idx] = Some(val);
    }

    /// Reads an indexed element, returning `None` for out-of-bounds or holes.
    pub fn get_element(&self, index: u32) -> Option<&JsVal> {
        if self.element_kind == ElementKind::Dictionary {
            return self.sparse_elements.get(&index);
        }
        self.dense_elements
            .get(index as usize)
            .and_then(|opt| opt.as_ref())
    }
}

/// Maximum number of polymorphic shape entries cached before transitioning to megamorphic.
pub const MAX_POLYMORPHIC_ENTRIES: usize = 4;

/// A single cached property access handler inside a `PropertyIcState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyIcEntry {
    pub receiver_shape: ShapeId,
    pub target_shape: Option<ShapeId>,
    pub holder_shape: ShapeId,
    pub slot_offset: u32,
    pub is_in_object: bool,
    pub is_own: bool,
    pub is_accessor: bool,
    pub field_rep: FieldRepresentation,
    pub validity_cell_id: Option<u32>,
    pub validity_generation: u64,
    pub hit_count: u64,
}

impl PropertyIcEntry {
    /// Checks whether this entry's prototype validity cell is still valid at its cached epoch.
    pub fn is_validity_intact(&self, shapes: &ShapeTransitionTable) -> bool {
        match self.validity_cell_id {
            None => true,
            Some(cid) => match shapes.get_validity_cell(cid) {
                Some(cell) => cell.valid && cell.generation == self.validity_generation,
                None => false,
            },
        }
    }
}

/// Inline cache state machine for a property load or store site (`E-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertyIcState {
    Uninitialized,
    Monomorphic(PropertyIcEntry),
    Polymorphic(Vec<PropertyIcEntry>),
    Megamorphic {
        fallback_hits: u64,
        unique_shapes_seen: u32,
    },
}

impl PropertyIcState {
    /// Returns the number of cached entries (0 for Uninitialized/Megamorphic, 1 for Mono, 2..=4 for Poly).
    pub fn entry_count(&self) -> usize {
        match self {
            PropertyIcState::Uninitialized | PropertyIcState::Megamorphic { .. } => 0,
            PropertyIcState::Monomorphic(_) => 1,
            PropertyIcState::Polymorphic(v) => v.len(),
        }
    }

    /// Returns `true` if the site is in monomorphic state.
    pub fn is_monomorphic(&self) -> bool {
        matches!(self, PropertyIcState::Monomorphic(_))
    }

    /// Returns `true` if the site is in polymorphic state.
    pub fn is_polymorphic(&self) -> bool {
        matches!(self, PropertyIcState::Polymorphic(_))
    }

    /// Returns `true` if the site has transitioned to megamorphic state.
    pub fn is_megamorphic(&self) -> bool {
        matches!(self, PropertyIcState::Megamorphic { .. })
    }
}

/// Shared direct-mapped megamorphic stub cache keyed by `(ShapeId, SymbolId)`.
#[derive(Debug, Clone)]
pub struct MegamorphicStubCache {
    buckets: Vec<Option<(ShapeId, SymbolId, PropertyIcEntry)>>,
    mask: usize,
    pub hits: u64,
    pub misses: u64,
}

impl MegamorphicStubCache {
    /// Creates a stub cache with `capacity` rounded up to a power of two (minimum 64).
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(64).next_power_of_two();
        Self {
            buckets: vec![None; cap],
            mask: cap - 1,
            hits: 0,
            misses: 0,
        }
    }

    #[inline]
    fn hash_slot(&self, shape: ShapeId, sym: SymbolId) -> usize {
        let mut h = (shape.0 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= (sym.0 as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 30;
        (h as usize) & self.mask
    }

    /// Probes the stub cache for `(shape, sym)` verifying prototype validity.
    pub fn probe(
        &mut self,
        shape: ShapeId,
        sym: SymbolId,
        shapes: &ShapeTransitionTable,
    ) -> Option<PropertyIcEntry> {
        let idx = self.hash_slot(shape, sym);
        if let Some((s, k, ref entry)) = self.buckets[idx] {
            if s == shape && k == sym && entry.is_validity_intact(shapes) {
                self.hits += 1;
                return Some(entry.clone());
            }
        }
        self.misses += 1;
        None
    }

    /// Inserts or overwrites a stub cache bucket.
    pub fn insert(&mut self, shape: ShapeId, sym: SymbolId, entry: PropertyIcEntry) {
        let idx = self.hash_slot(shape, sym);
        self.buckets[idx] = Some((shape, sym, entry));
    }

    /// Clears all entries depending on `cell_id`.
    pub fn invalidate_cell(&mut self, cell_id: u32) {
        for bucket in &mut self.buckets {
            let matches = match bucket {
                Some((_, _, entry)) => entry.validity_cell_id == Some(cell_id),
                None => false,
            };
            if matches {
                *bucket = None;
            }
        }
    }

    /// Clears the entire megamorphic stub cache.
    pub fn clear(&mut self) {
        for bucket in &mut self.buckets {
            *bucket = None;
        }
    }
}

/// Target entry for a `CallIcSite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallTargetEntry {
    pub callee_fn_id: u32,
    pub receiver_shape: ShapeId,
    pub call_count: u64,
}

/// Call-site Inline Cache (`E-04`) tracking monomorphic/polymorphic/megamorphic callees
/// for speculative inlining decisions.
#[derive(Debug, Clone)]
pub struct CallIcSite {
    pub site_id: u32,
    pub bytecode_offset: u32,
    pub targets: Vec<CallTargetEntry>,
    pub megamorphic: bool,
    pub total_calls: u64,
    pub last_arg_count: u8,
    pub constant_arg_count: Option<u8>,
}

impl CallIcSite {
    /// Creates an uninitialized call IC site.
    pub fn new(site_id: u32, bytecode_offset: u32) -> Self {
        Self {
            site_id,
            bytecode_offset,
            targets: Vec::new(),
            megamorphic: false,
            total_calls: 0,
            last_arg_count: 0,
            constant_arg_count: None,
        }
    }

    /// Records a call observation at this site.
    pub fn record_call(&mut self, callee_fn_id: u32, receiver_shape: ShapeId, arg_count: u8) {
        self.total_calls += 1;
        if self.total_calls == 1 {
            self.constant_arg_count = Some(arg_count);
        } else if self.constant_arg_count != Some(arg_count) {
            self.constant_arg_count = None;
        }
        self.last_arg_count = arg_count;

        if self.megamorphic {
            return;
        }

        if let Some(entry) = self
            .targets
            .iter_mut()
            .find(|e| e.callee_fn_id == callee_fn_id && e.receiver_shape == receiver_shape)
        {
            entry.call_count += 1;
            return;
        }

        if self.targets.len() < MAX_POLYMORPHIC_ENTRIES {
            self.targets.push(CallTargetEntry {
                callee_fn_id,
                receiver_shape,
                call_count: 1,
            });
        } else {
            self.targets.clear();
            self.megamorphic = true;
        }
    }

    /// Returns the sole monomorphic callee ID if this site is monomorphic and hot enough.
    pub fn monomorphic_inline_candidate(&self, min_calls: u64) -> Option<u32> {
        if !self.megamorphic && self.targets.len() == 1 && self.total_calls >= min_calls {
            Some(self.targets[0].callee_fn_id)
        } else {
            None
        }
    }

    /// Returns the dominant callee when polymorphic (if >= 80% of calls hit one target).
    pub fn dominant_callee(&self) -> Option<(u32, f64)> {
        if self.megamorphic || self.targets.is_empty() || self.total_calls == 0 {
            return None;
        }
        let best = self.targets.iter().max_by_key(|e| e.call_count)?;
        let share = best.call_count as f64 / self.total_calls as f64;
        Some((best.callee_fn_id, share))
    }
}

/// Element-kind Inline Cache (`E-05`) tracking array/indexed access specialization.
#[derive(Debug, Clone)]
pub struct ElementKindIc {
    pub site_id: u32,
    pub bytecode_offset: u32,
    pub observed_kind: Option<ElementKind>,
    pub seen_out_of_bounds: bool,
    pub seen_hole: bool,
    pub seen_negative_index: bool,
    pub access_count: u64,
    pub transitions: u32,
}

impl ElementKindIc {
    /// Creates a new uninitialized element-kind IC.
    pub fn new(site_id: u32, bytecode_offset: u32) -> Self {
        Self {
            site_id,
            bytecode_offset,
            observed_kind: None,
            seen_out_of_bounds: false,
            seen_hole: false,
            seen_negative_index: false,
            access_count: 0,
            transitions: 0,
        }
    }

    /// Records an indexed access with its observed `ElementKind`, index, and hole/OOB flags.
    pub fn record_access(
        &mut self,
        kind: ElementKind,
        index: i64,
        is_oob: bool,
        is_hole: bool,
    ) {
        self.access_count += 1;
        if index < 0 {
            self.seen_negative_index = true;
        }
        if is_oob {
            self.seen_out_of_bounds = true;
        }
        if is_hole {
            self.seen_hole = true;
        }

        let effective_kind = if self.seen_negative_index {
            ElementKind::Dictionary
        } else if is_hole {
            kind.to_holey()
        } else {
            kind
        };

        match self.observed_kind {
            None => {
                self.observed_kind = Some(effective_kind);
            }
            Some(prev) => {
                let joined = prev.join(effective_kind);
                if joined != prev {
                    self.observed_kind = Some(joined);
                    self.transitions += 1;
                }
            }
        }
    }

    /// Returns `true` if the JIT can omit hole checks at this element site.
    pub fn can_omit_hole_check(&self) -> bool {
        !self.seen_hole
            && !self.seen_out_of_bounds
            && self.observed_kind.map(ElementKind::is_packed).unwrap_or(false)
    }

    /// Returns `true` if the site is specialized for unboxed `PackedSmi` fast loads/stores.
    pub fn is_packed_smi_fast_path(&self) -> bool {
        self.observed_kind == Some(ElementKind::PackedSmi)
            && !self.seen_out_of_bounds
            && !self.seen_negative_index
    }
}

/// Telemetry counters for `InlineCacheTable`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IcTableStats {
    pub load_sites: usize,
    pub store_sites: usize,
    pub call_sites: usize,
    pub element_sites: usize,
    pub mono_hits: u64,
    pub poly_hits: u64,
    pub mega_hits: u64,
    pub ic_misses: u64,
    pub invalidations: u64,
}

/// Centralized table managing all property load/store ICs, call ICs, element-kind ICs,
/// and the shared megamorphic stub cache (`E-03..E-05`).
#[derive(Debug, Clone)]
pub struct InlineCacheTable {
    load_sites: HashMap<u32, PropertyIcState>,
    store_sites: HashMap<u32, PropertyIcState>,
    call_sites: HashMap<u32, CallIcSite>,
    element_sites: HashMap<u32, ElementKindIc>,
    mega_cache: MegamorphicStubCache,
    stats: IcTableStats,
}

impl InlineCacheTable {
    /// Creates an empty IC table with a 256-bucket megamorphic stub cache.
    pub fn new() -> Self {
        Self {
            load_sites: HashMap::new(),
            store_sites: HashMap::new(),
            call_sites: HashMap::new(),
            element_sites: HashMap::new(),
            mega_cache: MegamorphicStubCache::new(256),
            stats: IcTableStats::default(),
        }
    }

    /// Returns the current `PropertyIcState` for a property load site.
    pub fn load_state(&self, site_id: u32) -> &PropertyIcState {
        self.load_sites
            .get(&site_id)
            .unwrap_or(&PropertyIcState::Uninitialized)
    }

    /// Returns the current `PropertyIcState` for a property store site.
    pub fn store_state(&self, site_id: u32) -> &PropertyIcState {
        self.store_sites
            .get(&site_id)
            .unwrap_or(&PropertyIcState::Uninitialized)
    }

    /// Probes a property load IC site for `(receiver_shape, sym)`.
    pub fn probe_load_ic(
        &mut self,
        site_id: u32,
        receiver_shape: ShapeId,
        sym: SymbolId,
        shapes: &ShapeTransitionTable,
    ) -> Option<PropertyIcEntry> {
        let state = self.load_sites.get_mut(&site_id)?;
        match state {
            PropertyIcState::Uninitialized => {
                self.stats.ic_misses += 1;
                None
            }
            PropertyIcState::Monomorphic(entry) => {
                if entry.receiver_shape == receiver_shape && entry.is_validity_intact(shapes) {
                    entry.hit_count += 1;
                    self.stats.mono_hits += 1;
                    Some(entry.clone())
                } else {
                    self.stats.ic_misses += 1;
                    None
                }
            }
            PropertyIcState::Polymorphic(entries) => {
                for entry in entries.iter_mut() {
                    if entry.receiver_shape == receiver_shape && entry.is_validity_intact(shapes) {
                        entry.hit_count += 1;
                        self.stats.poly_hits += 1;
                        return Some(entry.clone());
                    }
                }
                self.stats.ic_misses += 1;
                None
            }
            PropertyIcState::Megamorphic { fallback_hits, .. } => {
                if let Some(entry) = self.mega_cache.probe(receiver_shape, sym, shapes) {
                    *fallback_hits += 1;
                    self.stats.mega_hits += 1;
                    Some(entry)
                } else {
                    self.stats.ic_misses += 1;
                    None
                }
            }
        }
    }

    /// Updates a property load IC site on a miss, transitioning Uninitialized -> Monomorphic
    /// -> Polymorphic (up to 4 shapes) -> Megamorphic.
    pub fn update_load_ic(
        &mut self,
        site_id: u32,
        sym: SymbolId,
        entry: PropertyIcEntry,
        shapes: &mut ShapeTransitionTable,
    ) {
        if let Some(cid) = entry.validity_cell_id {
            shapes.register_ic_validity_dependency(cid, site_id);
        }
        let state = self
            .load_sites
            .entry(site_id)
            .or_insert(PropertyIcState::Uninitialized);
        Self::transition_ic_state(state, sym, entry, &mut self.mega_cache);
        self.stats.load_sites = self.load_sites.len();
    }

    /// Probes a property store IC site for `(receiver_shape, sym)`.
    pub fn probe_store_ic(
        &mut self,
        site_id: u32,
        receiver_shape: ShapeId,
        sym: SymbolId,
        shapes: &ShapeTransitionTable,
    ) -> Option<PropertyIcEntry> {
        let state = self.store_sites.get_mut(&site_id)?;
        match state {
            PropertyIcState::Uninitialized => {
                self.stats.ic_misses += 1;
                None
            }
            PropertyIcState::Monomorphic(entry) => {
                if entry.receiver_shape == receiver_shape && entry.is_validity_intact(shapes) {
                    entry.hit_count += 1;
                    self.stats.mono_hits += 1;
                    Some(entry.clone())
                } else {
                    self.stats.ic_misses += 1;
                    None
                }
            }
            PropertyIcState::Polymorphic(entries) => {
                for entry in entries.iter_mut() {
                    if entry.receiver_shape == receiver_shape && entry.is_validity_intact(shapes) {
                        entry.hit_count += 1;
                        self.stats.poly_hits += 1;
                        return Some(entry.clone());
                    }
                }
                self.stats.ic_misses += 1;
                None
            }
            PropertyIcState::Megamorphic { fallback_hits, .. } => {
                if let Some(entry) = self.mega_cache.probe(receiver_shape, sym, shapes) {
                    *fallback_hits += 1;
                    self.stats.mega_hits += 1;
                    Some(entry)
                } else {
                    self.stats.ic_misses += 1;
                    None
                }
            }
        }
    }

    /// Updates a property store IC site on a miss.
    pub fn update_store_ic(
        &mut self,
        site_id: u32,
        sym: SymbolId,
        entry: PropertyIcEntry,
        shapes: &mut ShapeTransitionTable,
    ) {
        if let Some(cid) = entry.validity_cell_id {
            shapes.register_ic_validity_dependency(cid, site_id);
        }
        let state = self
            .store_sites
            .entry(site_id)
            .or_insert(PropertyIcState::Uninitialized);
        Self::transition_ic_state(state, sym, entry, &mut self.mega_cache);
        self.stats.store_sites = self.store_sites.len();
    }

    fn transition_ic_state(
        state: &mut PropertyIcState,
        sym: SymbolId,
        new_entry: PropertyIcEntry,
        mega_cache: &mut MegamorphicStubCache,
    ) {
        match state {
            PropertyIcState::Uninitialized => {
                *state = PropertyIcState::Monomorphic(new_entry);
            }
            PropertyIcState::Monomorphic(existing) => {
                if existing.receiver_shape == new_entry.receiver_shape {
                    *existing = new_entry;
                } else {
                    let prev = existing.clone();
                    *state = PropertyIcState::Polymorphic(vec![prev, new_entry]);
                }
            }
            PropertyIcState::Polymorphic(entries) => {
                if let Some(slot) = entries
                    .iter_mut()
                    .find(|e| e.receiver_shape == new_entry.receiver_shape)
                {
                    *slot = new_entry;
                    return;
                }
                if entries.len() < MAX_POLYMORPHIC_ENTRIES {
                    entries.push(new_entry);
                } else {
                    let seen = (entries.len() + 1) as u32;
                    for e in entries.drain(..) {
                        mega_cache.insert(e.receiver_shape, sym, e);
                    }
                    mega_cache.insert(new_entry.receiver_shape, sym, new_entry);
                    *state = PropertyIcState::Megamorphic {
                        fallback_hits: 0,
                        unique_shapes_seen: seen,
                    };
                }
            }
            PropertyIcState::Megamorphic {
                unique_shapes_seen, ..
            } => {
                *unique_shapes_seen = unique_shapes_seen.saturating_add(1);
                mega_cache.insert(new_entry.receiver_shape, sym, new_entry);
            }
        }
    }

    /// Records a call IC observation at `site_id`.
    pub fn record_call(
        &mut self,
        site_id: u32,
        bytecode_offset: u32,
        callee_fn_id: u32,
        receiver_shape: ShapeId,
        arg_count: u8,
    ) -> &CallIcSite {
        let site = self
            .call_sites
            .entry(site_id)
            .or_insert_with(|| CallIcSite::new(site_id, bytecode_offset));
        site.record_call(callee_fn_id, receiver_shape, arg_count);
        self.stats.call_sites = self.call_sites.len();
        self.call_sites.get(&site_id).expect("inserted above")
    }

    /// Returns a reference to a `CallIcSite`.
    pub fn get_call_site(&self, site_id: u32) -> Option<&CallIcSite> {
        self.call_sites.get(&site_id)
    }

    /// Records an element access IC observation at `site_id`.
    pub fn record_element_access(
        &mut self,
        site_id: u32,
        bytecode_offset: u32,
        kind: ElementKind,
        index: i64,
        is_oob: bool,
        is_hole: bool,
    ) -> &ElementKindIc {
        let site = self
            .element_sites
            .entry(site_id)
            .or_insert_with(|| ElementKindIc::new(site_id, bytecode_offset));
        site.record_access(kind, index, is_oob, is_hole);
        self.stats.element_sites = self.element_sites.len();
        self.element_sites.get(&site_id).expect("inserted above")
    }

    /// Returns a reference to an `ElementKindIc`.
    pub fn get_element_site(&self, site_id: u32) -> Option<&ElementKindIc> {
        self.element_sites.get(&site_id)
    }

    /// Invalidates all IC sites that were registered against a list of site IDs or a validity cell.
    pub fn invalidate_sites(&mut self, site_ids: &[u32], cell_id: Option<u32>) -> usize {
        let mut cleared = 0usize;
        for &sid in site_ids {
            if let Some(st) = self.load_sites.get_mut(&sid) {
                *st = PropertyIcState::Uninitialized;
                cleared += 1;
            }
            if let Some(st) = self.store_sites.get_mut(&sid) {
                *st = PropertyIcState::Uninitialized;
                cleared += 1;
            }
        }
        if let Some(cid) = cell_id {
            self.mega_cache.invalidate_cell(cid);
        }
        self.stats.invalidations += cleared as u64;
        cleared
    }

    /// Clears all inline caches and the megamorphic stub cache.
    pub fn invalidate_all(&mut self) {
        self.load_sites.clear();
        self.store_sites.clear();
        self.call_sites.clear();
        self.element_sites.clear();
        self.mega_cache.clear();
        self.stats.invalidations += 1;
    }

    /// Returns telemetry counters for this IC table.
    pub fn stats(&self) -> &IcTableStats {
        &self.stats
    }

    /// Returns a reference to the megamorphic stub cache.
    pub fn mega_cache(&self) -> &MegamorphicStubCache {
        &self.mega_cache
    }
}

impl Default for InlineCacheTable {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// SECTION 2: E-06 — ESCAPE ANALYSIS & SCALAR REPLACEMENT
// ============================================================================

/// SSA value identifier inside the speculative JIT IR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct IrValueId(pub u32);

/// Basic block identifier inside an `IrFunction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct IrBlockId(pub u32);

/// Virtual register allocated for a scalarized object field or array element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct VirtualReg(pub u32);

/// Binary arithmetic/comparison operations represented in the escape-analysis IR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IrBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    StrictEq,
    Lt,
    Le,
    Gt,
    Ge,
}

/// SSA IR instructions analyzed and rewritten by `ScalarReplacementPass`.
#[derive(Debug, Clone, PartialEq)]
pub enum IrInst {
    /// Materializes a constant value.
    Const { dst: IrValueId, val: JsVal },
    /// Allocates a JS object with `shape` and optional initial `(offset, name, val)` fields.
    AllocObject {
        dst: IrValueId,
        shape: ShapeId,
        init_fields: Vec<(u32, String, IrValueId)>,
    },
    /// Allocates a fixed-length JS array with `element_kind` and `length`.
    AllocArray {
        dst: IrValueId,
        element_kind: ElementKind,
        length: usize,
    },
    /// Loads a named/offset property from `obj`.
    LoadField {
        dst: IrValueId,
        obj: IrValueId,
        field_offset: u32,
        field_name: String,
    },
    /// Stores `val` into a property of `obj`.
    StoreField {
        obj: IrValueId,
        field_offset: u32,
        field_name: String,
        val: IrValueId,
    },
    /// Loads an indexed element from `arr` at constant index `const_index` (or dynamic `idx_val`).
    LoadElement {
        dst: IrValueId,
        arr: IrValueId,
        const_index: Option<usize>,
        idx_val: Option<IrValueId>,
    },
    /// Stores `val` into `arr` at `const_index` (or dynamic `idx_val`).
    StoreElement {
        arr: IrValueId,
        const_index: Option<usize>,
        idx_val: Option<IrValueId>,
        val: IrValueId,
    },
    /// SSA Phi node merging values from predecessor blocks.
    Phi {
        dst: IrValueId,
        incoming: Vec<(IrBlockId, IrValueId)>,
    },
    /// Binary operation.
    BinOp {
        dst: IrValueId,
        op: IrBinOp,
        lhs: IrValueId,
        rhs: IrValueId,
    },
    /// Copy / move from a virtual register (emitted after scalar replacement).
    CopyVReg { dst: IrValueId, vreg: VirtualReg },
    /// Write `val` into a virtual register (emitted after scalar replacement).
    WriteVReg { vreg: VirtualReg, val: IrValueId },
    /// Function call; `callee_no_escape_args` indicates which argument positions are known
    /// via interprocedural summary not to escape globally.
    Call {
        dst: IrValueId,
        callee_fn_id: u32,
        args: Vec<IrValueId>,
        callee_no_escape_args: Vec<bool>,
    },
    /// Stores a value into a global binding (causes `GlobalEscape`).
    StoreGlobal { name: String, val: IrValueId },
    /// Deoptimization safepoint carrying live values and bytecode offset.
    Safepoint {
        bytecode_offset: u32,
        live_vals: Vec<IrValueId>,
    },
    /// Conditional branch.
    Branch {
        cond: IrValueId,
        then_bb: IrBlockId,
        else_bb: IrBlockId,
    },
    /// Unconditional jump.
    Jump { target: IrBlockId },
    /// Function return (causes `GlobalEscape` of returned allocations).
    Return { val: Option<IrValueId> },
}

impl IrInst {
    /// Returns the destination `IrValueId` defined by this instruction, if any.
    pub fn defined_value(&self) -> Option<IrValueId> {
        match self {
            IrInst::Const { dst, .. }
            | IrInst::AllocObject { dst, .. }
            | IrInst::AllocArray { dst, .. }
            | IrInst::LoadField { dst, .. }
            | IrInst::LoadElement { dst, .. }
            | IrInst::Phi { dst, .. }
            | IrInst::BinOp { dst, .. }
            | IrInst::CopyVReg { dst, .. }
            | IrInst::Call { dst, .. } => Some(*dst),
            _ => None,
        }
    }

    /// Collects all `IrValueId` operands read by this instruction.
    pub fn used_values(&self) -> Vec<IrValueId> {
        match self {
            IrInst::Const { .. } | IrInst::CopyVReg { .. } | IrInst::Jump { .. } => Vec::new(),
            IrInst::AllocObject { init_fields, .. } => {
                init_fields.iter().map(|(_, _, v)| *v).collect()
            }
            IrInst::AllocArray { .. } => Vec::new(),
            IrInst::LoadField { obj, .. } => vec![*obj],
            IrInst::StoreField { obj, val, .. } => vec![*obj, *val],
            IrInst::LoadElement { arr, idx_val, .. } => {
                let mut v = vec![*arr];
                if let Some(i) = idx_val {
                    v.push(*i);
                }
                v
            }
            IrInst::StoreElement {
                arr, idx_val, val, ..
            } => {
                let mut v = vec![*arr, *val];
                if let Some(i) = idx_val {
                    v.push(*i);
                }
                v
            }
            IrInst::Phi { incoming, .. } => incoming.iter().map(|(_, v)| *v).collect(),
            IrInst::BinOp { lhs, rhs, .. } => vec![*lhs, *rhs],
            IrInst::WriteVReg { val, .. } => vec![*val],
            IrInst::Call { args, .. } => args.clone(),
            IrInst::StoreGlobal { val, .. } => vec![*val],
            IrInst::Safepoint { live_vals, .. } => live_vals.clone(),
            IrInst::Branch { cond, .. } => vec![*cond],
            IrInst::Return { val } => val.into_iter().copied().collect(),
        }
    }
}

/// A basic block in an `IrFunction`.
#[derive(Debug, Clone)]
pub struct IrBlock {
    pub id: IrBlockId,
    pub insts: Vec<IrInst>,
}

impl IrBlock {
    /// Creates an empty basic block with `id`.
    pub fn new(id: IrBlockId) -> Self {
        Self {
            id,
            insts: Vec::new(),
        }
    }

    /// Appends an instruction to the block.
    pub fn push(&mut self, inst: IrInst) {
        self.insts.push(inst);
    }

    /// Returns the successor block IDs referenced by the block's terminator.
    pub fn successors(&self) -> Vec<IrBlockId> {
        match self.insts.last() {
            Some(IrInst::Jump { target }) => vec![*target],
            Some(IrInst::Branch {
                then_bb, else_bb, ..
            }) => vec![*then_bb, *else_bb],
            _ => Vec::new(),
        }
    }
}

/// An SSA IR function suitable for escape analysis and scalar replacement.
#[derive(Debug, Clone)]
pub struct IrFunction {
    pub fn_id: u32,
    pub name: String,
    pub params: Vec<IrValueId>,
    pub blocks: Vec<IrBlock>,
    next_value_id: u32,
}

impl IrFunction {
    /// Creates a new `IrFunction` with `param_count` parameter values.
    pub fn new(fn_id: u32, name: impl Into<String>, param_count: u32) -> Self {
        let params = (0..param_count).map(IrValueId).collect();
        Self {
            fn_id,
            name: name.into(),
            params,
            blocks: Vec::new(),
            next_value_id: param_count,
        }
    }

    /// Allocates a fresh `IrValueId`.
    pub fn fresh_val(&mut self) -> IrValueId {
        let id = IrValueId(self.next_value_id);
        self.next_value_id += 1;
        id
    }

    /// Appends a new empty basic block and returns its `IrBlockId`.
    pub fn add_block(&mut self) -> IrBlockId {
        let id = IrBlockId(self.blocks.len() as u32);
        self.blocks.push(IrBlock::new(id));
        id
    }

    /// Returns a mutable reference to basic block `id`.
    pub fn block_mut(&mut self, id: IrBlockId) -> Option<&mut IrBlock> {
        self.blocks.get_mut(id.0 as usize)
    }

    /// Returns a reference to basic block `id`.
    pub fn block(&self, id: IrBlockId) -> Option<&IrBlock> {
        self.blocks.get(id.0 as usize)
    }

    /// Computes the predecessor list for every basic block in the CFG.
    pub fn predecessors(&self) -> HashMap<IrBlockId, Vec<IrBlockId>> {
        let mut preds: HashMap<IrBlockId, Vec<IrBlockId>> = HashMap::new();
        for b in &self.blocks {
            preds.entry(b.id).or_default();
        }
        for b in &self.blocks {
            for succ in b.successors() {
                preds.entry(succ).or_default().push(b.id);
            }
        }
        preds
    }

    /// Returns the total instruction count across all blocks.
    pub fn instruction_count(&self) -> usize {
        self.blocks.iter().map(|b| b.insts.len()).sum()
    }
}

/// Escape lattice state for an allocation site (`E-06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EscapeState {
    /// Allocation never leaves the current function frame; eligible for scalar replacement!
    NoEscape,
    /// Allocation is passed to a callee that does not leak it globally, but cannot be
    /// scalarized unless the callee is inlined.
    ArgEscape,
    /// Allocation escapes to heap, global variables, return value, or unknown callee.
    GlobalEscape,
}

impl EscapeState {
    /// Lattice join returning the more conservative escape state.
    #[inline]
    pub fn join(self, other: Self) -> Self {
        if self >= other {
            self
        } else {
            other
        }
    }
}

/// Reason explaining why an allocation escaped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EscapeReason {
    ReturnedFromFunction,
    StoredIntoGlobal(String),
    PassedToCall { callee_fn_id: u32, arg_index: usize },
    StoredIntoEscapingObject { container_alloc: u32 },
    MergedWithEscapingPhi { phi_val: IrValueId },
    DynamicElementIndexing,
    ArrayTooLargeForScalarization(usize),
}

/// Kind of allocation tracked by an `AllocationNode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocationKind {
    Object {
        shape: ShapeId,
    },
    Array {
        element_kind: ElementKind,
        length: usize,
    },
}

/// A node in the `EscapeGraph` representing an object or array allocation site.
#[derive(Debug, Clone)]
pub struct AllocationNode {
    pub alloc_id: u32,
    pub ir_val: IrValueId,
    pub block_id: IrBlockId,
    pub inst_index: usize,
    pub kind: AllocationKind,
    pub escape_state: EscapeState,
    /// Field offset -> IR values stored into that field.
    pub field_stores: BTreeMap<u32, Vec<IrValueId>>,
    /// Field offset -> canonical property name.
    pub field_names: BTreeMap<u32, String>,
    /// Other IR values (e.g., Phis) that may alias this allocation.
    pub aliases: Vec<IrValueId>,
    /// Diagnostic reasons explaining any non-`NoEscape` promotion.
    pub escape_reasons: Vec<EscapeReason>,
}

impl AllocationNode {
    /// Returns `true` if this allocation is eligible for scalar replacement.
    pub fn can_scalarize(&self) -> bool {
        self.escape_state == EscapeState::NoEscape
    }
}

/// Maximum array length eligible for full scalar replacement.
pub const MAX_SCALARIZED_ARRAY_LEN: usize = 16;

/// Connection graph for intraprocedural escape analysis (`E-06`).
#[derive(Debug, Clone)]
pub struct EscapeGraph {
    pub nodes: Vec<AllocationNode>,
    /// Maps an `IrValueId` to the set of `alloc_id`s it may point to.
    pub points_to: HashMap<IrValueId, BTreeSet<u32>>,
    /// Deferred value-flow edges `src -> dst` (e.g., from Phi operands to Phi dst).
    pub flow_edges: HashMap<IrValueId, Vec<IrValueId>>,
    /// Reverse index from allocation `IrValueId` to `alloc_id`.
    pub val_to_alloc: HashMap<IrValueId, u32>,
}

impl EscapeGraph {
    /// Constructs and solves the connection graph for `func`.
    pub fn analyze(func: &IrFunction) -> Self {
        let mut graph = Self {
            nodes: Vec::new(),
            points_to: HashMap::new(),
            flow_edges: HashMap::new(),
            val_to_alloc: HashMap::new(),
        };

        // Pass 1: Discover all allocation sites and collect field/phi/escape constraints.
        let mut initial_escapes: Vec<(u32, EscapeState, EscapeReason)> = Vec::new();
        let mut phi_defs: Vec<(IrValueId, Vec<IrValueId>)> = Vec::new();
        let mut field_store_records: Vec<(IrValueId, u32, String, IrValueId)> = Vec::new();
        let mut elem_store_records: Vec<(IrValueId, Option<usize>, IrValueId)> = Vec::new();
        let mut dynamic_elem_objs: Vec<IrValueId> = Vec::new();
        let mut returned_vals: Vec<IrValueId> = Vec::new();
        let mut global_stored_vals: Vec<(String, IrValueId)> = Vec::new();
        let mut call_args_records: Vec<(u32, Vec<(usize, IrValueId, bool)>)> = Vec::new();

        for block in &func.blocks {
            for (inst_idx, inst) in block.insts.iter().enumerate() {
                match inst {
                    IrInst::AllocObject {
                        dst,
                        shape,
                        init_fields,
                    } => {
                        let alloc_id = graph.nodes.len() as u32;
                        let mut field_stores: BTreeMap<u32, Vec<IrValueId>> = BTreeMap::new();
                        let mut field_names: BTreeMap<u32, String> = BTreeMap::new();
                        for (off, name, val) in init_fields {
                            field_stores.entry(*off).or_default().push(*val);
                            field_names.insert(*off, name.clone());
                        }
                        graph.nodes.push(AllocationNode {
                            alloc_id,
                            ir_val: *dst,
                            block_id: block.id,
                            inst_index: inst_idx,
                            kind: AllocationKind::Object { shape: *shape },
                            escape_state: EscapeState::NoEscape,
                            field_stores,
                            field_names,
                            aliases: vec![*dst],
                            escape_reasons: Vec::new(),
                        });
                        graph.points_to.entry(*dst).or_default().insert(alloc_id);
                        graph.val_to_alloc.insert(*dst, alloc_id);
                    }
                    IrInst::AllocArray {
                        dst,
                        element_kind,
                        length,
                    } => {
                        let alloc_id = graph.nodes.len() as u32;
                        graph.nodes.push(AllocationNode {
                            alloc_id,
                            ir_val: *dst,
                            block_id: block.id,
                            inst_index: inst_idx,
                            kind: AllocationKind::Array {
                                element_kind: *element_kind,
                                length: *length,
                            },
                            escape_state: EscapeState::NoEscape,
                            field_stores: BTreeMap::new(),
                            field_names: BTreeMap::new(),
                            aliases: vec![*dst],
                            escape_reasons: Vec::new(),
                        });
                        graph.points_to.entry(*dst).or_default().insert(alloc_id);
                        graph.val_to_alloc.insert(*dst, alloc_id);
                        if *length > MAX_SCALARIZED_ARRAY_LEN {
                            initial_escapes.push((
                                alloc_id,
                                EscapeState::ArgEscape,
                                EscapeReason::ArrayTooLargeForScalarization(*length),
                            ));
                        }
                    }
                    IrInst::StoreField {
                        obj,
                        field_offset,
                        field_name,
                        val,
                    } => {
                        field_store_records.push((*obj, *field_offset, field_name.clone(), *val));
                    }
                    IrInst::StoreElement {
                        arr,
                        const_index,
                        val,
                        ..
                    } => {
                        if const_index.is_none() {
                            dynamic_elem_objs.push(*arr);
                        }
                        elem_store_records.push((*arr, *const_index, *val));
                    }
                    IrInst::LoadElement {
                        arr, const_index, ..
                    } => {
                        if const_index.is_none() {
                            dynamic_elem_objs.push(*arr);
                        }
                    }
                    IrInst::Phi { dst, incoming } => {
                        let srcs: Vec<IrValueId> = incoming.iter().map(|(_, v)| *v).collect();
                        for &s in &srcs {
                            graph.flow_edges.entry(s).or_default().push(*dst);
                        }
                        phi_defs.push((*dst, srcs));
                    }
                    IrInst::Return { val: Some(v) } => {
                        returned_vals.push(*v);
                    }
                    IrInst::StoreGlobal { name, val } => {
                        global_stored_vals.push((name.clone(), *val));
                    }
                    IrInst::Call {
                        callee_fn_id,
                        args,
                        callee_no_escape_args,
                        ..
                    } => {
                        let mut arg_info = Vec::with_capacity(args.len());
                        for (i, &arg) in args.iter().enumerate() {
                            let no_escape =
                                callee_no_escape_args.get(i).copied().unwrap_or(false);
                            arg_info.push((i, arg, no_escape));
                        }
                        call_args_records.push((*callee_fn_id, arg_info));
                    }
                    _ => {}
                }
            }
        }

        // Pass 2: Fixed-point points-to propagation through Phi nodes.
        let mut changed = true;
        while changed {
            changed = false;
            for (dst, srcs) in &phi_defs {
                let mut merged = graph.points_to.get(dst).cloned().unwrap_or_default();
                let before = merged.len();
                for src in srcs {
                    if let Some(src_set) = graph.points_to.get(src) {
                        merged.extend(src_set.iter().copied());
                    }
                }
                if merged.len() > before {
                    for &alloc_id in &merged {
                        let aliases = &mut graph.nodes[alloc_id as usize].aliases;
                        if !aliases.contains(dst) {
                            aliases.push(*dst);
                        }
                    }
                    graph.points_to.insert(*dst, merged);
                    changed = true;
                }
            }
        }

        // Pass 3: Attach field/element store edges to pointed-to AllocationNodes.
        for (obj, off, name, val) in &field_store_records {
            if let Some(allocs) = graph.points_to.get(obj).cloned() {
                for alloc_id in allocs {
                    let node = &mut graph.nodes[alloc_id as usize];
                    node.field_stores.entry(*off).or_default().push(*val);
                    node.field_names.entry(*off).or_insert_with(|| name.clone());
                }
            } else {
                // Storing into an external/parameter object causes `val` to GlobalEscape!
                if let Some(val_allocs) = graph.points_to.get(val).cloned() {
                    for val_alloc in val_allocs {
                        initial_escapes.push((
                            val_alloc,
                            EscapeState::GlobalEscape,
                            EscapeReason::StoredIntoEscapingObject {
                                container_alloc: u32::MAX,
                            },
                        ));
                    }
                }
            }
        }

        for (arr, const_idx, val) in &elem_store_records {
            if let Some(allocs) = graph.points_to.get(arr).cloned() {
                for alloc_id in allocs {
                    if let Some(idx) = const_idx {
                        let node = &mut graph.nodes[alloc_id as usize];
                        node.field_stores
                            .entry(*idx as u32)
                            .or_default()
                            .push(*val);
                        node.field_names
                            .entry(*idx as u32)
                            .or_insert_with(|| format!("[{}]", idx));
                    }
                }
            }
        }

        // Dynamic element indexing prevents static scalarization (marks ArgEscape).
        for arr in &dynamic_elem_objs {
            if let Some(allocs) = graph.points_to.get(arr).cloned() {
                for alloc_id in allocs {
                    initial_escapes.push((
                        alloc_id,
                        EscapeState::ArgEscape,
                        EscapeReason::DynamicElementIndexing,
                    ));
                }
            }
        }

        // Seed direct escape roots: Return, StoreGlobal, Call arguments, mixed Phis.
        for v in &returned_vals {
            if let Some(allocs) = graph.points_to.get(v).cloned() {
                for alloc_id in allocs {
                    initial_escapes.push((
                        alloc_id,
                        EscapeState::GlobalEscape,
                        EscapeReason::ReturnedFromFunction,
                    ));
                }
            }
        }

        for (gname, v) in &global_stored_vals {
            if let Some(allocs) = graph.points_to.get(v).cloned() {
                for alloc_id in allocs {
                    initial_escapes.push((
                        alloc_id,
                        EscapeState::GlobalEscape,
                        EscapeReason::StoredIntoGlobal(gname.clone()),
                    ));
                }
            }
        }

        for (callee_fn_id, args) in &call_args_records {
            for &(arg_idx, arg_val, no_escape) in args {
                if let Some(allocs) = graph.points_to.get(&arg_val).cloned() {
                    let target_state = if no_escape {
                        EscapeState::ArgEscape
                    } else {
                        EscapeState::GlobalEscape
                    };
                    for alloc_id in allocs {
                        initial_escapes.push((
                            alloc_id,
                            target_state,
                            EscapeReason::PassedToCall {
                                callee_fn_id: *callee_fn_id,
                                arg_index: arg_idx,
                            },
                        ));
                    }
                }
            }
        }

        // A Phi that merges an allocation with a non-allocation (e.g. parameter or multiple
        // distinct allocations) cannot be cleanly scalarized without virtual-object splitting.
        for (phi_dst, srcs) in &phi_defs {
            if let Some(allocs) = graph.points_to.get(phi_dst).cloned() {
                let has_external_input = srcs
                    .iter()
                    .any(|s| !graph.points_to.contains_key(s));
                if allocs.len() > 1 || has_external_input {
                    for alloc_id in allocs {
                        initial_escapes.push((
                            alloc_id,
                            EscapeState::ArgEscape,
                            EscapeReason::MergedWithEscapingPhi { phi_val: *phi_dst },
                        ));
                    }
                }
            }
        }

        // Pass 4: Worklist fixed-point escape propagation along field stores.
        let mut worklist: VecDeque<u32> = VecDeque::new();
        for (alloc_id, state, reason) in initial_escapes {
            let node = &mut graph.nodes[alloc_id as usize];
            let next = node.escape_state.join(state);
            if next != node.escape_state {
                node.escape_state = next;
                worklist.push_back(alloc_id);
            }
            if !node.escape_reasons.contains(&reason) {
                node.escape_reasons.push(reason);
            }
        }

        while let Some(container_id) = worklist.pop_front() {
            let container_state = graph.nodes[container_id as usize].escape_state;
            if container_state == EscapeState::NoEscape {
                continue;
            }
            let stored_vals: Vec<IrValueId> = graph.nodes[container_id as usize]
                .field_stores
                .values()
                .flat_map(|v| v.iter().copied())
                .collect();

            for val in stored_vals {
                if let Some(child_allocs) = graph.points_to.get(&val).cloned() {
                    for child_id in child_allocs {
                        let child = &mut graph.nodes[child_id as usize];
                        let next = child.escape_state.join(container_state);
                        if next != child.escape_state {
                            child.escape_state = next;
                            child.escape_reasons.push(
                                EscapeReason::StoredIntoEscapingObject {
                                    container_alloc: container_id,
                                },
                            );
                            worklist.push_back(child_id);
                        }
                    }
                }
            }
        }

        graph
    }

    /// Returns the `AllocationNode` for a given IR allocation value, if present.
    pub fn node_for_value(&self, val: IrValueId) -> Option<&AllocationNode> {
        self.val_to_alloc
            .get(&val)
            .and_then(|&id| self.nodes.get(id as usize))
    }

    /// Returns all allocations classified as `NoEscape`.
    pub fn no_escape_nodes(&self) -> Vec<&AllocationNode> {
        self.nodes
            .iter()
            .filter(|n| n.escape_state == EscapeState::NoEscape)
            .collect()
    }
}

/// Describes a single scalarized object field mapped to a `VirtualReg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalarizedField {
    pub alloc_id: u32,
    pub alloc_val: IrValueId,
    pub field_offset: u32,
    pub field_name: String,
    pub vreg: VirtualReg,
}

/// Source used to reconstruct a scalarized object's field during deoptimization.
#[derive(Debug, Clone, PartialEq)]
pub enum DeoptFieldSource {
    /// Read the current value from this virtual register.
    VReg(VirtualReg),
    /// Materialize a constant `JsVal`.
    Constant(JsVal),
    /// Reference another scalarized nested virtual object by `alloc_id`.
    NestedVirtualObject(u32),
}

/// Deoptimization materialization metadata for a scalarized object (`E-06`).
///
/// If a speculative guard fails at `bytecode_offset` while a scalarized object is live,
/// the deoptimizer allocates a real `JsObjectInstance` using `kind` and populates each
/// field from `fields`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeoptObjectDesc {
    pub alloc_id: u32,
    pub original_val: IrValueId,
    pub bytecode_offset: u32,
    pub kind: AllocationKind,
    pub fields: Vec<(u32, String, DeoptFieldSource)>,
}

/// Summary metrics for a `ScalarReplacementPass` execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EscapeAnalysisStats {
    pub total_allocations: usize,
    pub no_escape_count: usize,
    pub arg_escape_count: usize,
    pub global_escape_count: usize,
    pub scalarized_allocations: usize,
    pub scalarized_fields: usize,
    pub eliminated_loads: usize,
    pub eliminated_stores: usize,
    pub deopt_descriptors_emitted: usize,
}

/// Output of running `ScalarReplacementPass` on an `IrFunction`.
#[derive(Debug, Clone)]
pub struct ScalarReplacementResult {
    pub escape_graph: EscapeGraph,
    pub scalarized_fields: Vec<ScalarizedField>,
    pub rewritten_function: IrFunction,
    /// Bytecode offset -> list of virtual objects that must be materialized on deopt.
    pub deopt_descriptors: BTreeMap<u32, Vec<DeoptObjectDesc>>,
    pub stats: EscapeAnalysisStats,
}

/// Escape Analysis & Scalar Replacement optimization pass (`E-06`).
#[derive(Debug, Clone, Default)]
pub struct ScalarReplacementPass;

impl ScalarReplacementPass {
    /// Creates a new `ScalarReplacementPass`.
    pub fn new() -> Self {
        Self
    }

    /// Runs escape analysis and replaces all `NoEscape` allocations with virtual registers,
    /// emitting `DeoptObjectDesc` metadata at every safepoint where a virtual object is live.
    pub fn run(&self, func: &IrFunction) -> ScalarReplacementResult {
        let graph = EscapeGraph::analyze(func);
        let mut stats = EscapeAnalysisStats {
            total_allocations: graph.nodes.len(),
            ..EscapeAnalysisStats::default()
        };

        let mut scalarized_alloc_ids: HashSet<u32> = HashSet::new();
        for node in &graph.nodes {
            match node.escape_state {
                EscapeState::NoEscape => {
                    stats.no_escape_count += 1;
                    scalarized_alloc_ids.insert(node.alloc_id);
                }
                EscapeState::ArgEscape => stats.arg_escape_count += 1,
                EscapeState::GlobalEscape => stats.global_escape_count += 1,
            }
        }

        // Allocate VirtualRegs for every field/element of every NoEscape allocation.
        let mut next_vreg: u32 = 0;
        let mut field_vreg_map: HashMap<(u32, u32), VirtualReg> = HashMap::new();
        let mut scalarized_fields: Vec<ScalarizedField> = Vec::new();

        for node in &graph.nodes {
            if !scalarized_alloc_ids.contains(&node.alloc_id) {
                continue;
            }
            let mut offsets: BTreeSet<u32> = node.field_stores.keys().copied().collect();
            if let AllocationKind::Array { length, .. } = node.kind {
                for i in 0..length {
                    offsets.insert(i as u32);
                }
            }
            // Also scan loads in case a field is read before being written (default Undefined).
            for block in &func.blocks {
                for inst in &block.insts {
                    match inst {
                        IrInst::LoadField {
                            obj, field_offset, ..
                        } if *obj == node.ir_val => {
                            offsets.insert(*field_offset);
                        }
                        IrInst::LoadElement {
                            arr,
                            const_index: Some(idx),
                            ..
                        } if *arr == node.ir_val => {
                            offsets.insert(*idx as u32);
                        }
                        _ => {}
                    }
                }
            }

            for off in offsets {
                let vreg = VirtualReg(next_vreg);
                next_vreg += 1;
                let fname = node
                    .field_names
                    .get(&off)
                    .cloned()
                    .unwrap_or_else(|| format!("slot_{}", off));
                field_vreg_map.insert((node.alloc_id, off), vreg);
                scalarized_fields.push(ScalarizedField {
                    alloc_id: node.alloc_id,
                    alloc_val: node.ir_val,
                    field_offset: off,
                    field_name: fname,
                    vreg,
                });
            }
        }

        stats.scalarized_allocations = scalarized_alloc_ids.len();
        stats.scalarized_fields = scalarized_fields.len();

        // Rewrite instructions and emit deopt materialization descriptors at safepoints.
        let mut rewritten = func.clone();
        let mut deopt_descriptors: BTreeMap<u32, Vec<DeoptObjectDesc>> = BTreeMap::new();
        let mut latest_field_val: HashMap<(u32, u32), IrValueId> = HashMap::new();

        for block in &mut rewritten.blocks {
            let mut new_insts: Vec<IrInst> = Vec::with_capacity(block.insts.len());
            for inst in &block.insts {
                match inst {
                    IrInst::AllocObject {
                        dst, init_fields, ..
                    } => {
                        if let Some(&alloc_id) = graph.val_to_alloc.get(dst) {
                            if scalarized_alloc_ids.contains(&alloc_id) {
                                // Emit initial virtual-register writes instead of heap allocation.
                                for (off, _, val) in init_fields {
                                    if let Some(&vreg) = field_vreg_map.get(&(alloc_id, *off)) {
                                        latest_field_val.insert((alloc_id, *off), *val);
                                        new_insts.push(IrInst::WriteVReg { vreg, val: *val });
                                    }
                                }
                                continue;
                            }
                        }
                        new_insts.push(inst.clone());
                    }
                    IrInst::AllocArray { dst, .. } => {
                        if let Some(&alloc_id) = graph.val_to_alloc.get(dst) {
                            if scalarized_alloc_ids.contains(&alloc_id) {
                                // Eliminated heap array allocation.
                                continue;
                            }
                        }
                        new_insts.push(inst.clone());
                    }
                    IrInst::StoreField {
                        obj,
                        field_offset,
                        val,
                        ..
                    } => {
                        if let Some(&alloc_id) = graph.val_to_alloc.get(obj) {
                            if scalarized_alloc_ids.contains(&alloc_id) {
                                if let Some(&vreg) = field_vreg_map.get(&(alloc_id, *field_offset))
                                {
                                    latest_field_val.insert((alloc_id, *field_offset), *val);
                                    new_insts.push(IrInst::WriteVReg { vreg, val: *val });
                                    stats.eliminated_stores += 1;
                                    continue;
                                }
                            }
                        }
                        new_insts.push(inst.clone());
                    }
                    IrInst::LoadField {
                        dst,
                        obj,
                        field_offset,
                        ..
                    } => {
                        if let Some(&alloc_id) = graph.val_to_alloc.get(obj) {
                            if scalarized_alloc_ids.contains(&alloc_id) {
                                if let Some(&vreg) = field_vreg_map.get(&(alloc_id, *field_offset))
                                {
                                    new_insts.push(IrInst::CopyVReg { dst: *dst, vreg });
                                    stats.eliminated_loads += 1;
                                    continue;
                                }
                            }
                        }
                        new_insts.push(inst.clone());
                    }
                    IrInst::StoreElement {
                        arr,
                        const_index: Some(idx),
                        val,
                        ..
                    } => {
                        if let Some(&alloc_id) = graph.val_to_alloc.get(arr) {
                            if scalarized_alloc_ids.contains(&alloc_id) {
                                if let Some(&vreg) = field_vreg_map.get(&(alloc_id, *idx as u32)) {
                                    latest_field_val.insert((alloc_id, *idx as u32), *val);
                                    new_insts.push(IrInst::WriteVReg { vreg, val: *val });
                                    stats.eliminated_stores += 1;
                                    continue;
                                }
                            }
                        }
                        new_insts.push(inst.clone());
                    }
                    IrInst::LoadElement {
                        dst,
                        arr,
                        const_index: Some(idx),
                        ..
                    } => {
                        if let Some(&alloc_id) = graph.val_to_alloc.get(arr) {
                            if scalarized_alloc_ids.contains(&alloc_id) {
                                if let Some(&vreg) = field_vreg_map.get(&(alloc_id, *idx as u32)) {
                                    new_insts.push(IrInst::CopyVReg { dst: *dst, vreg });
                                    stats.eliminated_loads += 1;
                                    continue;
                                }
                            }
                        }
                        new_insts.push(inst.clone());
                    }
                    IrInst::Safepoint {
                        bytecode_offset,
                        live_vals,
                    } => {
                        let mut filtered_live = Vec::with_capacity(live_vals.len());
                        for &lv in live_vals {
                            if let Some(&alloc_id) = graph.val_to_alloc.get(&lv) {
                                if scalarized_alloc_ids.contains(&alloc_id) {
                                    let node = &graph.nodes[alloc_id as usize];
                                    let mut field_sources = Vec::new();
                                    for sf in scalarized_fields
                                        .iter()
                                        .filter(|f| f.alloc_id == alloc_id)
                                    {
                                        let src = match latest_field_val
                                            .get(&(alloc_id, sf.field_offset))
                                        {
                                            Some(&fv) => {
                                                if let Some(&nested_id) = graph.val_to_alloc.get(&fv)
                                                {
                                                    if scalarized_alloc_ids.contains(&nested_id) {
                                                        DeoptFieldSource::NestedVirtualObject(
                                                            nested_id,
                                                        )
                                                    } else {
                                                        DeoptFieldSource::VReg(sf.vreg)
                                                    }
                                                } else {
                                                    DeoptFieldSource::VReg(sf.vreg)
                                                }
                                            }
                                            None => DeoptFieldSource::Constant(JsVal::Undefined),
                                        };
                                        field_sources.push((
                                            sf.field_offset,
                                            sf.field_name.clone(),
                                            src,
                                        ));
                                    }
                                    deopt_descriptors.entry(*bytecode_offset).or_default().push(
                                        DeoptObjectDesc {
                                            alloc_id,
                                            original_val: lv,
                                            bytecode_offset: *bytecode_offset,
                                            kind: node.kind.clone(),
                                            fields: field_sources,
                                        },
                                    );
                                    stats.deopt_descriptors_emitted += 1;
                                    continue;
                                }
                            }
                            filtered_live.push(lv);
                        }
                        new_insts.push(IrInst::Safepoint {
                            bytecode_offset: *bytecode_offset,
                            live_vals: filtered_live,
                        });
                    }
                    other => new_insts.push(other.clone()),
                }
            }
            block.insts = new_insts;
        }

        ScalarReplacementResult {
            escape_graph: graph,
            scalarized_fields,
            rewritten_function: rewritten,
            deopt_descriptors,
            stats,
        }
    }
}

// ============================================================================
// SECTION 3: E-07 — REGEXP DFA FAST-PATH COMPILER (REDoS-FREE)
// ============================================================================

/// 256-bit character class bitset for O(1) byte membership & equivalence-class partitioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CharClassBitset {
    words: [u64; 4],
}

impl CharClassBitset {
    /// Empty bitset matching no bytes.
    pub const EMPTY: CharClassBitset = CharClassBitset { words: [0; 4] };

    /// Full bitset matching all 256 byte values.
    pub const ALL: CharClassBitset = CharClassBitset {
        words: [u64::MAX; 4],
    };

    /// Creates an empty bitset.
    #[inline]
    pub const fn new() -> Self {
        Self::EMPTY
    }

    /// Creates a bitset containing a single byte.
    #[inline]
    pub fn single(b: u8) -> Self {
        let mut s = Self::EMPTY;
        s.set(b);
        s
    }

    /// Creates a bitset matching a single byte, optionally ASCII case-insensitive.
    pub fn single_with_case(b: u8, ignore_case: bool) -> Self {
        let mut s = Self::EMPTY;
        s.set(b);
        if ignore_case {
            if b.is_ascii_lowercase() {
                s.set(b.to_ascii_uppercase());
            } else if b.is_ascii_uppercase() {
                s.set(b.to_ascii_lowercase());
            }
        }
        s
    }

    /// Creates a bitset for inclusive byte range `[lo..=hi]`.
    pub fn from_range(lo: u8, hi: u8, ignore_case: bool) -> Self {
        let mut s = Self::EMPTY;
        if lo <= hi {
            for b in lo..=hi {
                s.set(b);
                if ignore_case {
                    if b.is_ascii_lowercase() {
                        s.set(b.to_ascii_uppercase());
                    } else if b.is_ascii_uppercase() {
                        s.set(b.to_ascii_lowercase());
                    }
                }
            }
        }
        s
    }

    /// ASCII digit class `\d` (`[0-9]`).
    pub fn digit() -> Self {
        Self::from_range(b'0', b'9', false)
    }

    /// ASCII word class `\w` (`[A-Za-z0-9_]`).
    pub fn word() -> Self {
        let mut s = Self::from_range(b'a', b'z', false);
        s.union_assign(&Self::from_range(b'A', b'Z', false));
        s.union_assign(&Self::from_range(b'0', b'9', false));
        s.set(b'_');
        s
    }

    /// ASCII whitespace class `\s`.
    pub fn whitespace() -> Self {
        let mut s = Self::EMPTY;
        for &b in b" \t\n\r\x0B\x0C" {
            s.set(b);
        }
        s
    }

    /// Matches any byte except `\n` and `\r` (`.` without `s` flag).
    pub fn dot_non_newline() -> Self {
        let mut s = Self::ALL;
        s.clear(b'\n');
        s.clear(b'\r');
        s
    }

    /// Sets membership of byte `b`.
    #[inline]
    pub fn set(&mut self, b: u8) {
        self.words[(b >> 6) as usize] |= 1u64 << (b & 63);
    }

    /// Clears membership of byte `b`.
    #[inline]
    pub fn clear(&mut self, b: u8) {
        self.words[(b >> 6) as usize] &= !(1u64 << (b & 63));
    }

    /// Returns `true` if byte `b` is in the set.
    #[inline]
    pub fn contains(&self, b: u8) -> bool {
        (self.words[(b >> 6) as usize] & (1u64 << (b & 63))) != 0
    }

    /// Returns the complement (bitwise NOT) of this bitset.
    #[inline]
    pub fn inverted(self) -> Self {
        Self {
            words: [
                !self.words[0],
                !self.words[1],
                !self.words[2],
                !self.words[3],
            ],
        }
    }

    /// Unions `other` into `self` in place.
    #[inline]
    pub fn union_assign(&mut self, other: &Self) {
        for i in 0..4 {
            self.words[i] |= other.words[i];
        }
    }

    /// Returns the intersection of `self` and `other`.
    #[inline]
    pub fn intersect(&self, other: &Self) -> Self {
        Self {
            words: [
                self.words[0] & other.words[0],
                self.words[1] & other.words[1],
                self.words[2] & other.words[2],
                self.words[3] & other.words[3],
            ],
        }
    }

    /// Returns `true` if no bytes are set.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words == [0; 4]
    }

    /// Returns the number of bytes set in this bitset.
    #[inline]
    pub fn count(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }

    /// If this bitset matches exactly one byte, returns `Some(byte)`.
    pub fn single_byte(&self) -> Option<u8> {
        if self.count() != 1 {
            return None;
        }
        for (wi, &w) in self.words.iter().enumerate() {
            if w != 0 {
                return Some((wi as u8) * 64 + (w.trailing_zeros() as u8));
            }
        }
        None
    }
}

/// Compilation flags for `RegExpDfaCompiler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RegExpFlags {
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub global: bool,
}

impl RegExpFlags {
    /// Parses a JS flags string (e.g. `"gi"`, `"ms"`).
    pub fn from_str_flags(s: &str) -> Self {
        let mut f = Self::default();
        for ch in s.chars() {
            match ch {
                'i' => f.ignore_case = true,
                'm' => f.multiline = true,
                's' => f.dot_all = true,
                'g' => f.global = true,
                _ => {}
            }
        }
        f
    }

    /// Encodes flags to a canonical string.
    pub fn to_flag_string(self) -> String {
        let mut s = String::new();
        if self.global {
            s.push('g');
        }
        if self.ignore_case {
            s.push('i');
        }
        if self.multiline {
            s.push('m');
        }
        if self.dot_all {
            s.push('s');
        }
        s
    }
}

/// Errors produced by `RegExpDfaCompiler`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegexCompileError {
    SyntaxError(String),
    UnsupportedForDfa(String),
    NfaStateLimitExceeded(usize),
    DfaStateLimitExceeded(usize),
}

impl fmt::Display for RegexCompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegexCompileError::SyntaxError(m) => write!(f, "RegExp syntax error: {}", m),
            RegexCompileError::UnsupportedForDfa(m) => {
                write!(f, "RegExp feature unsupported by DFA fast-path: {}", m)
            }
            RegexCompileError::NfaStateLimitExceeded(n) => {
                write!(f, "RegExp NFA state limit exceeded ({})", n)
            }
            RegexCompileError::DfaStateLimitExceeded(n) => {
                write!(f, "RegExp DFA state limit exceeded ({})", n)
            }
        }
    }
}

/// Internal AST produced by the RegExp recursive-descent parser.
#[derive(Debug, Clone)]
enum RegexAst {
    Empty,
    CharClass(CharClassBitset),
    Concat(Vec<RegexAst>),
    Alt(Vec<RegexAst>),
    Repeat {
        inner: Box<RegexAst>,
        min: usize,
        max: Option<usize>,
    },
    StartAnchor,
    EndAnchor,
}

struct RegexParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    flags: RegExpFlags,
}

impl<'a> RegexParser<'a> {
    fn new(pattern: &'a str, flags: RegExpFlags) -> Self {
        Self {
            bytes: pattern.as_bytes(),
            pos: 0,
            flags,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        Some(b)
    }

    fn parse_root(&mut self) -> Result<RegexAst, RegexCompileError> {
        let ast = self.parse_alternation()?;
        if self.pos < self.bytes.len() {
            return Err(RegexCompileError::SyntaxError(format!(
                "unexpected trailing character at offset {}",
                self.pos
            )));
        }
        Ok(ast)
    }

    fn parse_alternation(&mut self) -> Result<RegexAst, RegexCompileError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some(b'|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.remove(0))
        } else {
            Ok(RegexAst::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<RegexAst, RegexCompileError> {
        let mut items = Vec::new();
        while let Some(b) = self.peek() {
            if b == b'|' || b == b')' {
                break;
            }
            items.push(self.parse_quantified()?);
        }
        match items.len() {
            0 => Ok(RegexAst::Empty),
            1 => Ok(items.remove(0)),
            _ => Ok(RegexAst::Concat(items)),
        }
    }

    fn parse_quantified(&mut self) -> Result<RegexAst, RegexCompileError> {
        let mut atom = self.parse_atom()?;
        while let Some(b) = self.peek() {
            match b {
                b'*' => {
                    self.pos += 1;
                    if self.peek() == Some(b'?') {
                        self.pos += 1;
                    }
                    atom = RegexAst::Repeat {
                        inner: Box::new(atom),
                        min: 0,
                        max: None,
                    };
                }
                b'+' => {
                    self.pos += 1;
                    if self.peek() == Some(b'?') {
                        self.pos += 1;
                    }
                    atom = RegexAst::Repeat {
                        inner: Box::new(atom),
                        min: 1,
                        max: None,
                    };
                }
                b'?' => {
                    self.pos += 1;
                    if self.peek() == Some(b'?') {
                        self.pos += 1;
                    }
                    atom = RegexAst::Repeat {
                        inner: Box::new(atom),
                        min: 0,
                        max: Some(1),
                    };
                }
                b'{' => {
                    let saved = self.pos;
                    if let Some((min, max)) = self.try_parse_counted_quantifier()? {
                        if self.peek() == Some(b'?') {
                            self.pos += 1;
                        }
                        if min > 128 || max.unwrap_or(0) > 128 {
                            return Err(RegexCompileError::UnsupportedForDfa(
                                "counted quantifier exceeds DFA expansion bound (128)".into(),
                            ));
                        }
                        atom = RegexAst::Repeat {
                            inner: Box::new(atom),
                            min,
                            max,
                        };
                    } else {
                        self.pos = saved;
                        break;
                    }
                }
                _ => break,
            }
        }
        Ok(atom)
    }

    fn try_parse_counted_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, RegexCompileError> {
        if self.next_byte() != Some(b'{') {
            return Ok(None);
        }
        let min = match self.parse_uint() {
            Some(v) => v,
            None => return Ok(None),
        };
        match self.peek() {
            Some(b'}') => {
                self.pos += 1;
                Ok(Some((min, Some(min))))
            }
            Some(b',') => {
                self.pos += 1;
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    Ok(Some((min, None)))
                } else {
                    let max = match self.parse_uint() {
                        Some(v) => v,
                        None => return Ok(None),
                    };
                    if self.next_byte() != Some(b'}') {
                        return Ok(None);
                    }
                    if max < min {
                        return Err(RegexCompileError::SyntaxError(
                            "quantifier numbers out of order".into(),
                        ));
                    }
                    Ok(Some((min, Some(max))))
                }
            }
            _ => Ok(None),
        }
    }

    fn parse_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut val: usize = 0;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                val = val.saturating_mul(10).saturating_add((b - b'0') as usize);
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

    fn parse_atom(&mut self) -> Result<RegexAst, RegexCompileError> {
        let b = self.next_byte().ok_or_else(|| {
            RegexCompileError::SyntaxError("unexpected end of pattern".into())
        })?;
        match b {
            b'^' => Ok(RegexAst::StartAnchor),
            b'$' => Ok(RegexAst::EndAnchor),
            b'.' => {
                let cc = if self.flags.dot_all {
                    CharClassBitset::ALL
                } else {
                    CharClassBitset::dot_non_newline()
                };
                Ok(RegexAst::CharClass(cc))
            }
            b'(' => {
                if self.peek() == Some(b'?') {
                    self.pos += 1;
                    match self.peek() {
                        Some(b':') => {
                            self.pos += 1;
                        }
                        Some(b'=') | Some(b'!') | Some(b'<') => {
                            return Err(RegexCompileError::UnsupportedForDfa(
                                "lookahead/lookbehind assertions require backtracking engine"
                                    .into(),
                            ));
                        }
                        _ => {
                            return Err(RegexCompileError::SyntaxError(
                                "invalid group modifier after '(?'".into(),
                            ));
                        }
                    }
                }
                let inner = self.parse_alternation()?;
                if self.next_byte() != Some(b')') {
                    return Err(RegexCompileError::SyntaxError(
                        "unclosed '(' group".into(),
                    ));
                }
                Ok(inner)
            }
            b'[' => self.parse_char_class(),
            b'\\' => self.parse_escape(),
            b'*' | b'+' | b'?' => Err(RegexCompileError::SyntaxError(format!(
                "nothing to repeat before '{}'",
                b as char
            ))),
            literal => Ok(RegexAst::CharClass(CharClassBitset::single_with_case(
                literal,
                self.flags.ignore_case,
            ))),
        }
    }

    fn parse_escape(&mut self) -> Result<RegexAst, RegexCompileError> {
        let esc = self.next_byte().ok_or_else(|| {
            RegexCompileError::SyntaxError("trailing backslash".into())
        })?;
        match esc {
            b'd' => Ok(RegexAst::CharClass(CharClassBitset::digit())),
            b'D' => Ok(RegexAst::CharClass(CharClassBitset::digit().inverted())),
            b'w' => Ok(RegexAst::CharClass(CharClassBitset::word())),
            b'W' => Ok(RegexAst::CharClass(CharClassBitset::word().inverted())),
            b's' => Ok(RegexAst::CharClass(CharClassBitset::whitespace())),
            b'S' => Ok(RegexAst::CharClass(CharClassBitset::whitespace().inverted())),
            b'b' | b'B' => Err(RegexCompileError::UnsupportedForDfa(
                "word boundary assertions not handled by pure byte DFA".into(),
            )),
            b'1'..=b'9' => Err(RegexCompileError::UnsupportedForDfa(
                "backreferences require backtracking engine".into(),
            )),
            b'n' => Ok(RegexAst::CharClass(CharClassBitset::single(b'\n'))),
            b'r' => Ok(RegexAst::CharClass(CharClassBitset::single(b'\r'))),
            b't' => Ok(RegexAst::CharClass(CharClassBitset::single(b'\t'))),
            b'0' => Ok(RegexAst::CharClass(CharClassBitset::single(0))),
            b'x' => {
                let h1 = self.next_byte().and_then(hex_nibble).ok_or_else(|| {
                    RegexCompileError::SyntaxError("invalid \\xHH hex escape".into())
                })?;
                let h2 = self.next_byte().and_then(hex_nibble).ok_or_else(|| {
                    RegexCompileError::SyntaxError("invalid \\xHH hex escape".into())
                })?;
                Ok(RegexAst::CharClass(CharClassBitset::single_with_case(
                    (h1 << 4) | h2,
                    self.flags.ignore_case,
                )))
            }
            other => Ok(RegexAst::CharClass(CharClassBitset::single_with_case(
                other,
                self.flags.ignore_case,
            ))),
        }
    }

    fn parse_char_class(&mut self) -> Result<RegexAst, RegexCompileError> {
        let mut negated = false;
        if self.peek() == Some(b'^') {
            negated = true;
            self.pos += 1;
        }
        let mut set = CharClassBitset::EMPTY;
        let mut first = true;
        while let Some(b) = self.peek() {
            if b == b']' && !first {
                self.pos += 1;
                if negated {
                    set = set.inverted();
                }
                return Ok(RegexAst::CharClass(set));
            }
            first = false;
            let item = self.parse_char_class_item()?;
            match item {
                ClassItem::Single(ch) => {
                    if self.peek() == Some(b'-')
                        && self.bytes.get(self.pos + 1).copied() != Some(b']')
                    {
                        self.pos += 1; // consume '-'
                        match self.parse_char_class_item()? {
                            ClassItem::Single(hi) => {
                                if hi < ch {
                                    return Err(RegexCompileError::SyntaxError(
                                        "character class range out of order".into(),
                                    ));
                                }
                                set.union_assign(&CharClassBitset::from_range(
                                    ch,
                                    hi,
                                    self.flags.ignore_case,
                                ));
                            }
                            ClassItem::Bitset(bs) => {
                                set.union_assign(&CharClassBitset::single_with_case(
                                    ch,
                                    self.flags.ignore_case,
                                ));
                                set.set(b'-');
                                set.union_assign(&bs);
                            }
                        }
                    } else {
                        set.union_assign(&CharClassBitset::single_with_case(
                            ch,
                            self.flags.ignore_case,
                        ));
                    }
                }
                ClassItem::Bitset(bs) => {
                    set.union_assign(&bs);
                }
            }
        }
        Err(RegexCompileError::SyntaxError(
            "unclosed '[' character class".into(),
        ))
    }

    fn parse_char_class_item(&mut self) -> Result<ClassItem, RegexCompileError> {
        let b = self.next_byte().ok_or_else(|| {
            RegexCompileError::SyntaxError("unclosed '[' character class".into())
        })?;
        if b != b'\\' {
            return Ok(ClassItem::Single(b));
        }
        let esc = self.next_byte().ok_or_else(|| {
            RegexCompileError::SyntaxError("trailing backslash in character class".into())
        })?;
        match esc {
            b'd' => Ok(ClassItem::Bitset(CharClassBitset::digit())),
            b'D' => Ok(ClassItem::Bitset(CharClassBitset::digit().inverted())),
            b'w' => Ok(ClassItem::Bitset(CharClassBitset::word())),
            b'W' => Ok(ClassItem::Bitset(CharClassBitset::word().inverted())),
            b's' => Ok(ClassItem::Bitset(CharClassBitset::whitespace())),
            b'S' => Ok(ClassItem::Bitset(CharClassBitset::whitespace().inverted())),
            b'n' => Ok(ClassItem::Single(b'\n')),
            b'r' => Ok(ClassItem::Single(b'\r')),
            b't' => Ok(ClassItem::Single(b'\t')),
            b'0' => Ok(ClassItem::Single(0)),
            b'x' => {
                let h1 = self.next_byte().and_then(hex_nibble).ok_or_else(|| {
                    RegexCompileError::SyntaxError("invalid \\xHH escape".into())
                })?;
                let h2 = self.next_byte().and_then(hex_nibble).ok_or_else(|| {
                    RegexCompileError::SyntaxError("invalid \\xHH escape".into())
                })?;
                Ok(ClassItem::Single((h1 << 4) | h2))
            }
            other => Ok(ClassItem::Single(other)),
        }
    }
}

enum ClassItem {
    Single(u8),
    Bitset(CharClassBitset),
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Extracts top-level `^` / `$` anchors and strips them from the inner AST.
/// Anchors nested inside alternations/quantifiers return `UnsupportedForDfa`.
fn strip_top_level_anchors(ast: RegexAst) -> Result<(bool, bool, RegexAst), RegexCompileError> {
    match ast {
        RegexAst::StartAnchor => Ok((true, false, RegexAst::Empty)),
        RegexAst::EndAnchor => Ok((false, true, RegexAst::Empty)),
        RegexAst::Concat(mut items) => {
            let mut anchored_start = false;
            let mut anchored_end = false;
            while matches!(items.first(), Some(RegexAst::StartAnchor)) {
                anchored_start = true;
                items.remove(0);
            }
            while matches!(items.last(), Some(RegexAst::EndAnchor)) {
                anchored_end = true;
                items.pop();
            }
            for item in &items {
                ensure_no_inner_anchors(item)?;
            }
            let body = match items.len() {
                0 => RegexAst::Empty,
                1 => items.remove(0),
                _ => RegexAst::Concat(items),
            };
            Ok((anchored_start, anchored_end, body))
        }
        other => {
            ensure_no_inner_anchors(&other)?;
            Ok((false, false, other))
        }
    }
}

fn ensure_no_inner_anchors(ast: &RegexAst) -> Result<(), RegexCompileError> {
    match ast {
        RegexAst::StartAnchor | RegexAst::EndAnchor => Err(RegexCompileError::UnsupportedForDfa(
            "interior anchors require backtracking or NFA simulation".into(),
        )),
        RegexAst::Concat(v) | RegexAst::Alt(v) => {
            for item in v {
                ensure_no_inner_anchors(item)?;
            }
            Ok(())
        }
        RegexAst::Repeat { inner, .. } => ensure_no_inner_anchors(inner),
        RegexAst::Empty | RegexAst::CharClass(_) => Ok(()),
    }
}

/// Extracts a mandatory exact literal byte prefix from `ast` for BMH acceleration.
fn extract_literal_prefix(ast: &RegexAst) -> Vec<u8> {
    let mut prefix = Vec::new();
    collect_literal_prefix(ast, &mut prefix);
    prefix
}

fn collect_literal_prefix(ast: &RegexAst, out: &mut Vec<u8>) -> bool {
    match ast {
        RegexAst::Empty => true,
        RegexAst::CharClass(cc) => {
            if let Some(b) = cc.single_byte() {
                out.push(b);
                true
            } else {
                false
            }
        }
        RegexAst::Concat(items) => {
            for item in items {
                if !collect_literal_prefix(item, out) {
                    return false;
                }
            }
            true
        }
        RegexAst::Repeat { inner, min, max } => {
            if *min == 0 {
                return false;
            }
            for _ in 0..*min {
                if !collect_literal_prefix(inner, out) {
                    return false;
                }
            }
            *max == Some(*min)
        }
        RegexAst::Alt(_) | RegexAst::StartAnchor | RegexAst::EndAnchor => false,
    }
}

/// Boyer-Moore-Horspool literal prefix searcher (`E-07`).
#[derive(Debug, Clone)]
pub struct BmhPrefixSearcher {
    needle: Vec<u8>,
    skip: [usize; 256],
}

impl BmhPrefixSearcher {
    /// Builds a BMH shift table for `needle`. Returns `None` if `needle` is empty.
    pub fn new(needle: Vec<u8>) -> Option<Self> {
        let len = needle.len();
        if len == 0 {
            return None;
        }
        let mut skip = [len; 256];
        for (i, &b) in needle.iter().enumerate().take(len - 1) {
            skip[b as usize] = len - 1 - i;
        }
        Some(Self { needle, skip })
    }

    /// Returns the literal prefix bytes.
    pub fn needle(&self) -> &[u8] {
        &self.needle
    }

    /// Finds the next occurrence of `needle` in `haystack[from..]`, returning its byte offset.
    pub fn find_from(&self, haystack: &[u8], from: usize) -> Option<usize> {
        let m = self.needle.len();
        let n = haystack.len();
        if m == 0 {
            return Some(from);
        }
        if from + m > n {
            return None;
        }
        let last = m - 1;
        let last_byte = self.needle[last];
        let mut i = from;
        while i + m <= n {
            let c = haystack[i + last];
            if c == last_byte && &haystack[i..i + m] == self.needle.as_slice() {
                return Some(i);
            }
            i += self.skip[c as usize];
        }
        None
    }
}

/// Thompson NFA state used during subset-construction compilation.
#[derive(Debug, Clone)]
struct NfaState {
    epsilons: Vec<usize>,
    transitions: Vec<(CharClassBitset, usize)>,
}

struct ThompsonNfa {
    states: Vec<NfaState>,
    start: usize,
    accept: usize,
    max_states: usize,
}

impl ThompsonNfa {
    fn build(ast: &RegexAst, max_states: usize) -> Result<Self, RegexCompileError> {
        let mut nfa = Self {
            states: Vec::new(),
            start: 0,
            accept: 0,
            max_states,
        };
        let (s, a) = nfa.compile_node(ast)?;
        nfa.start = s;
        nfa.accept = a;
        Ok(nfa)
    }

    fn new_state(&mut self) -> Result<usize, RegexCompileError> {
        if self.states.len() >= self.max_states {
            return Err(RegexCompileError::NfaStateLimitExceeded(self.max_states));
        }
        let id = self.states.len();
        self.states.push(NfaState {
            epsilons: Vec::new(),
            transitions: Vec::new(),
        });
        Ok(id)
    }

    fn compile_node(&mut self, ast: &RegexAst) -> Result<(usize, usize), RegexCompileError> {
        match ast {
            RegexAst::Empty | RegexAst::StartAnchor | RegexAst::EndAnchor => {
                let s = self.new_state()?;
                let a = self.new_state()?;
                self.states[s].epsilons.push(a);
                Ok((s, a))
            }
            RegexAst::CharClass(cc) => {
                let s = self.new_state()?;
                let a = self.new_state()?;
                self.states[s].transitions.push((*cc, a));
                Ok((s, a))
            }
            RegexAst::Concat(items) => {
                if items.is_empty() {
                    return self.compile_node(&RegexAst::Empty);
                }
                let (first_s, mut prev_a) = self.compile_node(&items[0])?;
                for item in &items[1..] {
                    let (s, a) = self.compile_node(item)?;
                    self.states[prev_a].epsilons.push(s);
                    prev_a = a;
                }
                Ok((first_s, prev_a))
            }
            RegexAst::Alt(branches) => {
                let s = self.new_state()?;
                let a = self.new_state()?;
                for b in branches {
                    let (bs, ba) = self.compile_node(b)?;
                    self.states[s].epsilons.push(bs);
                    self.states[ba].epsilons.push(a);
                }
                Ok((s, a))
            }
            RegexAst::Repeat { inner, min, max } => {
                let mut frags: Vec<(usize, usize)> = Vec::new();
                for _ in 0..*min {
                    frags.push(self.compile_node(inner)?);
                }
                match max {
                    Some(hi) => {
                        let optional_count = hi.saturating_sub(*min);
                        for _ in 0..optional_count {
                            let s = self.new_state()?;
                            let a = self.new_state()?;
                            let (is, ia) = self.compile_node(inner)?;
                            self.states[s].epsilons.push(is);
                            self.states[s].epsilons.push(a);
                            self.states[ia].epsilons.push(a);
                            frags.push((s, a));
                        }
                    }
                    None => {
                        // Kleene star tail: inner*
                        let s = self.new_state()?;
                        let a = self.new_state()?;
                        let (is, ia) = self.compile_node(inner)?;
                        self.states[s].epsilons.push(is);
                        self.states[s].epsilons.push(a);
                        self.states[ia].epsilons.push(is);
                        self.states[ia].epsilons.push(a);
                        frags.push((s, a));
                    }
                }
                if frags.is_empty() {
                    return self.compile_node(&RegexAst::Empty);
                }
                let (first_s, mut prev_a) = frags[0];
                for &(s, a) in &frags[1..] {
                    self.states[prev_a].epsilons.push(s);
                    prev_a = a;
                }
                Ok((first_s, prev_a))
            }
        }
    }

    fn epsilon_closure(&self, seeds: &[usize]) -> Vec<usize> {
        let mut visited = vec![false; self.states.len()];
        let mut stack: Vec<usize> = Vec::new();
        for &s in seeds {
            if !visited[s] {
                visited[s] = true;
                stack.push(s);
            }
        }
        while let Some(u) = stack.pop() {
            for &v in &self.states[u].epsilons {
                if !visited[v] {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        let mut out: Vec<usize> = visited
            .into_iter()
            .enumerate()
            .filter_map(|(i, v)| if v { Some(i) } else { None })
            .collect();
        out.sort_unstable();
        out
    }

    /// Computes minimal byte equivalence classes so DFA transition tables stay compact.
    fn compute_equivalence_classes(&self) -> ([u8; 256], Vec<u8>) {
        // Collect all distinct CharClassBitsets used on NFA transitions.
        let mut bitsets: Vec<CharClassBitset> = Vec::new();
        for st in &self.states {
            for (cc, _) in &st.transitions {
                if !bitsets.contains(cc) {
                    bitsets.push(*cc);
                }
            }
        }
        // Signature per byte: which bitsets contain this byte.
        let mut sig_to_class: HashMap<Vec<u64>, u8> = HashMap::new();
        let mut byte_to_class = [0u8; 256];
        let mut representatives: Vec<u8> = Vec::new();
        let word_count = (bitsets.len() + 63) / 64;

        for byte_val in 0..=255u8 {
            let mut sig = vec![0u64; word_count.max(1)];
            for (idx, bs) in bitsets.iter().enumerate() {
                if bs.contains(byte_val) {
                    sig[idx / 64] |= 1u64 << (idx % 64);
                }
            }
            let class_id = if let Some(&cid) = sig_to_class.get(&sig) {
                cid
            } else {
                let cid = representatives.len() as u8;
                sig_to_class.insert(sig, cid);
                representatives.push(byte_val);
                cid
            };
            byte_to_class[byte_val as usize] = class_id;
        }
        (byte_to_class, representatives)
    }
}

/// Sentinel transition target indicating a dead (non-accepting trap) state.
pub const DFA_DEAD_STATE: u32 = u32::MAX;

/// A single state in a `CompiledDfa`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DfaState {
    pub id: u32,
    pub is_accepting: bool,
    /// Transition table indexed by character equivalence class (`0..num_classes`).
    pub transitions: Vec<u32>,
}

/// Match result returned by `CompiledDfa::find` and `CompiledDfa::find_all`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DfaMatch {
    pub start: usize,
    pub end: usize,
}

impl DfaMatch {
    /// Extracts the matched slice from `input`.
    pub fn as_str<'a>(&self, input: &'a str) -> &'a str {
        &input[self.start..self.end]
    }
}

/// Compiled linear-time DFA with optional Boyer-Moore-Horspool literal prefix accelerator (`E-07`).
#[derive(Debug, Clone)]
pub struct CompiledDfa {
    pub pattern: String,
    pub flags: RegExpFlags,
    pub anchored_start: bool,
    pub anchored_end: bool,
    pub start_state: u32,
    pub states: Vec<DfaState>,
    pub byte_to_class: [u8; 256],
    pub num_classes: usize,
    pub prefix_accelerator: Option<BmhPrefixSearcher>,
    /// Linear-time `(?s:.)*(?:pattern)` search DFA for O(n) unanchored matching.
    unanchored_states: Vec<DfaState>,
    unanchored_byte_to_class: [u8; 256],
}

impl CompiledDfa {
    /// Steps the DFA from `state` on a single `byte`, returning the next state or `DFA_DEAD_STATE`.
    #[inline]
    pub fn step(&self, state: u32, byte: u8) -> u32 {
        let class_id = self.byte_to_class[byte as usize] as usize;
        self.states[state as usize].transitions[class_id]
    }

    /// Runs the DFA starting strictly at `start_pos` in `bytes`, returning the longest match end.
    fn match_at(&self, bytes: &[u8], start_pos: usize) -> Option<usize> {
        if self.anchored_start && start_pos != 0 {
            if !(self.flags.multiline && start_pos > 0 && bytes[start_pos - 1] == b'\n') {
                return None;
            }
        }
        let mut state = self.start_state;
        let mut last_accept: Option<usize> = None;

        if self.states[state as usize].is_accepting {
            if !self.anchored_end
                || start_pos == bytes.len()
                || (self.flags.multiline && bytes.get(start_pos) == Some(&b'\n'))
            {
                last_accept = Some(start_pos);
            }
        }

        for (offset, &b) in bytes[start_pos..].iter().enumerate() {
            state = self.step(state, b);
            if state == DFA_DEAD_STATE {
                break;
            }
            let pos = start_pos + offset + 1;
            if self.states[state as usize].is_accepting {
                if !self.anchored_end
                    || pos == bytes.len()
                    || (self.flags.multiline && bytes.get(pos) == Some(&b'\n'))
                {
                    last_accept = Some(pos);
                }
            }
        }
        last_accept
    }

    /// Single-pass O(n) unanchored scan returning `true` if any match exists in `bytes[from..]`.
    fn has_unanchored_match(&self, bytes: &[u8], from: usize) -> bool {
        if self.unanchored_states.is_empty() {
            return true;
        }
        let mut state: u32 = 0;
        if self.unanchored_states[0].is_accepting
            && (!self.anchored_end
                || from == bytes.len()
                || (self.flags.multiline && bytes.get(from) == Some(&b'\n')))
        {
            return true;
        }
        for (offset, &b) in bytes[from..].iter().enumerate() {
            let class_id = self.unanchored_byte_to_class[b as usize] as usize;
            state = self.unanchored_states[state as usize].transitions[class_id];
            if state == DFA_DEAD_STATE {
                return false;
            }
            let pos = from + offset + 1;
            if self.unanchored_states[state as usize].is_accepting
                && (!self.anchored_end
                    || pos == bytes.len()
                    || (self.flags.multiline && bytes.get(pos) == Some(&b'\n')))
            {
                return true;
            }
        }
        false
    }

    /// Returns `true` if `input` matches the pattern anywhere (respecting `^`/`$` anchors).
    pub fn is_match(&self, input: &str) -> bool {
        if !self.anchored_start && !self.unanchored_states.is_empty() {
            return self.has_unanchored_match(input.as_bytes(), 0);
        }
        self.find(input).is_some()
    }

    /// Finds the leftmost match in `input`, using BMH prefix acceleration when available.
    pub fn find(&self, input: &str) -> Option<DfaMatch> {
        self.find_from(input, 0)
    }

    /// Finds the leftmost match starting at or after byte offset `from`.
    pub fn find_from(&self, input: &str, from: usize) -> Option<DfaMatch> {
        let bytes = input.as_bytes();
        if from > bytes.len() {
            return None;
        }
        if self.anchored_start && !self.flags.multiline {
            if from != 0 {
                return None;
            }
            return self
                .match_at(bytes, 0)
                .map(|end| DfaMatch { start: 0, end });
        }

        if let Some(ref bmh) = self.prefix_accelerator {
            let mut pos = from;
            while let Some(candidate) = bmh.find_from(bytes, pos) {
                if let Some(end) = self.match_at(bytes, candidate) {
                    return Some(DfaMatch {
                        start: candidate,
                        end,
                    });
                }
                pos = candidate + 1;
            }
            return None;
        }

        // O(n) pre-filter via unanchored search DFA: avoids O(n^2) scanning on non-matching inputs!
        if !self.anchored_start && !self.has_unanchored_match(bytes, from) {
            return None;
        }

        for start in from..=bytes.len() {
            if let Some(end) = self.match_at(bytes, start) {
                return Some(DfaMatch { start, end });
            }
        }
        None
    }

    /// Finds all non-overlapping matches in `input`.
    pub fn find_all(&self, input: &str) -> Vec<DfaMatch> {
        let mut matches = Vec::new();
        let mut pos = 0usize;
        let len = input.len();
        while pos <= len {
            match self.find_from(input, pos) {
                Some(m) => {
                    let next_pos = if m.end > m.start { m.end } else { m.end + 1 };
                    matches.push(m);
                    pos = next_pos;
                }
                None => break,
            }
        }
        matches
    }

    /// Replaces all non-overlapping matches in `input` with `replacement`.
    pub fn replace_all(&self, input: &str, replacement: &str) -> String {
        let matches = self.find_all(input);
        if matches.is_empty() {
            return input.to_owned();
        }
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0usize;
        for m in matches {
            out.push_str(&input[cursor..m.start]);
            out.push_str(replacement);
            cursor = m.end;
        }
        out.push_str(&input[cursor..]);
        out
    }

    /// Returns the number of states in the compiled DFA.
    pub fn state_count(&self) -> usize {
        self.states.len()
    }
}

/// Thompson NFA -> Subset-Construction DFA compiler (`E-07`).
#[derive(Debug, Clone)]
pub struct RegExpDfaCompiler {
    pub max_nfa_states: usize,
    pub max_dfa_states: usize,
}

impl RegExpDfaCompiler {
    /// Creates a compiler with safe default state limits (1024 NFA / 2048 DFA).
    pub fn new() -> Self {
        Self {
            max_nfa_states: 1024,
            max_dfa_states: 2048,
        }
    }

    /// Creates a compiler with custom NFA/DFA state bounds.
    pub fn with_limits(max_nfa_states: usize, max_dfa_states: usize) -> Self {
        Self {
            max_nfa_states,
            max_dfa_states,
        }
    }

    /// Compiles `pattern` with `flags` into a linear-time `CompiledDfa`.
    pub fn compile(&self, pattern: &str, flags: RegExpFlags) -> Result<CompiledDfa, RegexCompileError> {
        let mut parser = RegexParser::new(pattern, flags);
        let raw_ast = parser.parse_root()?;
        let (anchored_start, anchored_end, body_ast) = strip_top_level_anchors(raw_ast)?;
        let prefix = extract_literal_prefix(&body_ast);
        let prefix_accelerator = if !flags.ignore_case && prefix.len() >= 2 {
            BmhPrefixSearcher::new(prefix)
        } else {
            None
        };

        let nfa = ThompsonNfa::build(&body_ast, self.max_nfa_states)?;
        let (dfa_states, byte_to_class, num_classes) = self.subset_construct(&nfa)?;

        // Build linear-time unanchored `(?s:.)*(?:body)` search DFA when not start-anchored.
        let (unanchored_states, unanchored_byte_to_class) = if !anchored_start {
            let unanchored_ast = RegexAst::Concat(vec![
                RegexAst::Repeat {
                    inner: Box::new(RegexAst::CharClass(CharClassBitset::ALL)),
                    min: 0,
                    max: None,
                },
                body_ast,
            ]);
            if let Ok(u_nfa) = ThompsonNfa::build(&unanchored_ast, self.max_nfa_states) {
                if let Ok((u_states, u_map, _)) = self.subset_construct(&u_nfa) {
                    (u_states, u_map)
                } else {
                    (Vec::new(), [0u8; 256])
                }
            } else {
                (Vec::new(), [0u8; 256])
            }
        } else {
            (Vec::new(), [0u8; 256])
        };

        Ok(CompiledDfa {
            pattern: pattern.to_owned(),
            flags,
            anchored_start,
            anchored_end,
            start_state: 0,
            states: dfa_states,
            byte_to_class,
            num_classes,
            prefix_accelerator,
            unanchored_states,
            unanchored_byte_to_class,
        })
    }

    fn subset_construct(
        &self,
        nfa: &ThompsonNfa,
    ) -> Result<(Vec<DfaState>, [u8; 256], usize), RegexCompileError> {
        let (byte_to_class, representatives) = nfa.compute_equivalence_classes();
        let num_classes = representatives.len();

        let start_set = nfa.epsilon_closure(&[nfa.start]);
        let mut subset_to_id: HashMap<Vec<usize>, u32> = HashMap::new();
        let mut worklist: VecDeque<(Vec<usize>, u32)> = VecDeque::new();
        let mut dfa_states: Vec<DfaState> = Vec::new();

        subset_to_id.insert(start_set.clone(), 0);
        dfa_states.push(DfaState {
            id: 0,
            is_accepting: start_set.contains(&nfa.accept),
            transitions: vec![DFA_DEAD_STATE; num_classes],
        });
        worklist.push_back((start_set, 0));

        while let Some((nfa_subset, dfa_id)) = worklist.pop_front() {
            for (class_id, &rep_byte) in representatives.iter().enumerate() {
                let mut moved: Vec<usize> = Vec::new();
                for &ns in &nfa_subset {
                    for (cc, target) in &nfa.states[ns].transitions {
                        if cc.contains(rep_byte) {
                            moved.push(*target);
                        }
                    }
                }
                if moved.is_empty() {
                    dfa_states[dfa_id as usize].transitions[class_id] = DFA_DEAD_STATE;
                    continue;
                }
                let next_subset = nfa.epsilon_closure(&moved);
                let target_dfa_id = if let Some(&existing) = subset_to_id.get(&next_subset) {
                    existing
                } else {
                    if dfa_states.len() >= self.max_dfa_states {
                        return Err(RegexCompileError::DfaStateLimitExceeded(
                            self.max_dfa_states,
                        ));
                    }
                    let new_id = dfa_states.len() as u32;
                    let is_acc = next_subset.contains(&nfa.accept);
                    subset_to_id.insert(next_subset.clone(), new_id);
                    dfa_states.push(DfaState {
                        id: new_id,
                        is_accepting: is_acc,
                        transitions: vec![DFA_DEAD_STATE; num_classes],
                    });
                    worklist.push_back((next_subset, new_id));
                    new_id
                };
                dfa_states[dfa_id as usize].transitions[class_id] = target_dfa_id;
            }
        }

        Ok((dfa_states, byte_to_class, num_classes))
    }
}

impl Default for RegExpDfaCompiler {
    fn default() -> Self {
        Self::new()
    }
}

/// Bounded cache of compiled RegExp DFAs keyed by `(pattern, flags)`.
#[derive(Debug, Clone)]
pub struct RegExpDfaCache {
    compiler: RegExpDfaCompiler,
    entries: HashMap<(String, RegExpFlags), CompiledDfa>,
    insertion_order: VecDeque<(String, RegExpFlags)>,
    capacity: usize,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub compile_fallbacks: u64,
}

impl RegExpDfaCache {
    /// Creates a DFA cache holding up to `capacity` compiled patterns.
    pub fn new(capacity: usize) -> Self {
        Self {
            compiler: RegExpDfaCompiler::new(),
            entries: HashMap::new(),
            insertion_order: VecDeque::new(),
            capacity: capacity.max(8),
            cache_hits: 0,
            cache_misses: 0,
            compile_fallbacks: 0,
        }
    }

    /// Returns a cached `CompiledDfa` or compiles and caches it on a miss.
    pub fn get_or_compile(
        &mut self,
        pattern: &str,
        flags: RegExpFlags,
    ) -> Result<&CompiledDfa, RegexCompileError> {
        let key = (pattern.to_owned(), flags);
        if self.entries.contains_key(&key) {
            self.cache_hits += 1;
            return Ok(self.entries.get(&key).expect("checked contains_key"));
        }
        self.cache_misses += 1;
        match self.compiler.compile(pattern, flags) {
            Ok(dfa) => {
                if self.entries.len() >= self.capacity {
                    if let Some(evicted) = self.insertion_order.pop_front() {
                        self.entries.remove(&evicted);
                    }
                }
                self.insertion_order.push_back(key.clone());
                self.entries.insert(key.clone(), dfa);
                Ok(self.entries.get(&key).expect("inserted above"))
            }
            Err(e) => {
                self.compile_fallbacks += 1;
                Err(e)
            }
        }
    }

    /// Returns the number of compiled DFAs currently cached.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ============================================================================
// SECTION 4: E-08 — BYTECODE CACHE CODEC (BINARY SERIALIZATION + CRC-32)
// ============================================================================

/// Magic header bytes identifying a serialized `priti12` bytecode cache blob.
pub const BYTECODE_CACHE_MAGIC: [u8; 8] = *b"PR12BCC\0";

/// Binary ABI version; bumped whenever instruction layout or header semantics change.
pub const BYTECODE_ABI_VERSION: u32 = 1;

/// Maximum number of chunks accepted during deserialization to guard against corrupt blobs.
pub const MAX_CACHED_CHUNKS: usize = 65_536;

/// Maximum number of instructions per chunk accepted during deserialization.
pub const MAX_CACHED_OPS_PER_CHUNK: usize = 1_048_576;

/// SHA-256 digest of a JavaScript source script/module used to validate cache freshness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct SourceHash(pub [u8; 32]);

impl SourceHash {
    /// Computes the deterministic SHA-256 digest of `source_bytes` in pure safe Rust.
    pub fn compute(source_bytes: &[u8]) -> Self {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];

        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];

        let bit_len = (source_bytes.len() as u64).wrapping_mul(8);
        let mut msg = Vec::with_capacity(source_bytes.len() + 72);
        msg.extend_from_slice(source_bytes);
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0x00);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());

        for chunk in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    chunk[i * 4],
                    chunk[i * 4 + 1],
                    chunk[i * 4 + 2],
                    chunk[i * 4 + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }

            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let temp1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(maj);

                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }

            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }

        let mut out = [0u8; 32];
        for (i, word) in h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        SourceHash(out)
    }

    /// Formats the digest as lowercase hexadecimal for `DiskResourceCache` keys.
    pub fn to_hex(&self) -> String {
        let mut s = String::with_capacity(64);
        for &b in &self.0 {
            s.push(hex_char(b >> 4));
            s.push(hex_char(b & 0x0f));
        }
        s
    }
}

#[inline]
fn hex_char(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'a' + (n - 10)) as char,
    }
}

/// Computes an IEEE 802.3 CRC-32 checksum over `data`.
pub fn crc32_compute(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Verifies `data` against an expected IEEE CRC-32 checksum.
#[inline]
pub fn crc32_verify(data: &[u8], expected: u32) -> bool {
    crc32_compute(data) == expected
}

/// Serializable `priti12` bytecode instruction for disk cache persistence (`E-08`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachedOp {
    Const(u32),
    Undefined,
    Null,
    True,
    False,
    Pop,
    Dup,
    LoadLocal(u16),
    StoreLocal(u16),
    LoadGlobal { name_const: u32, ic_slot: u16 },
    StoreGlobal { name_const: u32, ic_slot: u16 },
    GetProp { name_const: u32, ic_slot: u16 },
    SetProp { name_const: u32, ic_slot: u16 },
    GetElem { ic_slot: u16 },
    SetElem { ic_slot: u16 },
    Add { fb_slot: u16 },
    Sub { fb_slot: u16 },
    Mul { fb_slot: u16 },
    Div { fb_slot: u16 },
    StrictEq { fb_slot: u16 },
    LessThan { fb_slot: u16 },
    Jump(u32),
    JumpIfFalse { target: u32, fb_slot: u16 },
    LoopBackedge { header_offset: u32, fb_slot: u16 },
    Call { arg_count: u8, ic_slot: u16 },
    NewObject { shape_hint_idx: u16 },
    NewArray { elem_kind: u8, initial_len: u16 },
    Return,
}

/// Serializable constant-pool entry.
#[derive(Debug, Clone, PartialEq)]
pub enum CachedConstant {
    Undefined,
    Null,
    Bool(bool),
    Int32(i32),
    Float64(f64),
    String(String),
    RegExp { pattern: String, flags: String },
    NestedChunk(u32),
}

/// Persisted Hidden-Class shape hint emitted by the compiler/profiler so warm startups
/// pre-populate `ShapeTransitionTable` without re-learning object layouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeHint {
    pub hint_id: u32,
    pub property_names: Vec<String>,
    pub in_object_slots: u16,
    pub element_kind: ElementKind,
}

/// Source-location line table entry for stack traces & devtools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineMappingEntry {
    pub bytecode_offset: u32,
    pub line: u32,
    pub column: u32,
}

/// Serializable compiled bytecode chunk for a single JS function or top-level script.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedFunctionChunk {
    pub name: String,
    pub param_count: u16,
    pub local_count: u16,
    pub max_stack: u16,
    pub feedback_slot_count: u16,
    pub is_strict: bool,
    pub is_generator: bool,
    pub is_async: bool,
    pub ops: Vec<CachedOp>,
    pub constants: Vec<CachedConstant>,
    pub shape_hints: Vec<ShapeHint>,
    pub line_map: Vec<LineMappingEntry>,
}

/// Fixed-size binary header of a `BytecodeCacheBlob` (56 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BytecodeCacheHeader {
    pub magic: [u8; 8],
    pub abi_version: u32,
    pub flags: u32,
    pub source_hash: SourceHash,
    pub chunk_count: u32,
    pub payload_len: u32,
    pub payload_crc32: u32,
}

/// Size in bytes of the serialized `BytecodeCacheHeader`.
pub const BYTECODE_HEADER_SIZE: usize = 8 + 4 + 4 + 32 + 4 + 4 + 4;

/// A serialized bytecode cache artifact ready for persistence in `DiskResourceCache`.
#[derive(Debug, Clone, PartialEq)]
pub struct BytecodeCacheBlob {
    pub header: BytecodeCacheHeader,
    pub bytes: Vec<u8>,
}

impl BytecodeCacheBlob {
    /// Returns the total byte size of the cache blob (header + payload).
    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// Generates a deterministic cache key suitable for `nirvana_net::DiskResourceCache`.
    pub fn disk_cache_key(&self, script_url: &str) -> String {
        format!(
            "priti12:bcc:v{}:{}:{}",
            self.header.abi_version,
            self.header.source_hash.to_hex(),
            script_url
        )
    }
}

/// Errors returned during bytecode cache serialization or deserialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BytecodeCodecError {
    InvalidMagic,
    AbiVersionMismatch { expected: u32, found: u32 },
    ChecksumMismatch { expected: u32, actual: u32 },
    SourceHashMismatch,
    UnexpectedEof,
    InvalidTag { context: &'static str, tag: u8 },
    InvalidUtf8,
    TrailingBytes(usize),
    LimitExceeded(&'static str),
}

impl fmt::Display for BytecodeCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BytecodeCodecError::InvalidMagic => write!(f, "invalid bytecode cache magic"),
            BytecodeCodecError::AbiVersionMismatch { expected, found } => {
                write!(
                    f,
                    "bytecode ABI version mismatch (expected {}, found {})",
                    expected, found
                )
            }
            BytecodeCodecError::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "bytecode CRC-32 mismatch (expected {:#010x}, actual {:#010x})",
                    expected, actual
                )
            }
            BytecodeCodecError::SourceHashMismatch => {
                write!(f, "bytecode cache source SHA-256 hash mismatch")
            }
            BytecodeCodecError::UnexpectedEof => write!(f, "unexpected EOF in bytecode cache"),
            BytecodeCodecError::InvalidTag { context, tag } => {
                write!(f, "invalid {} tag {:#04x}", context, tag)
            }
            BytecodeCodecError::InvalidUtf8 => write!(f, "invalid UTF-8 string in bytecode cache"),
            BytecodeCodecError::TrailingBytes(n) => {
                write!(f, "unexpected {} trailing bytes in bytecode cache", n)
            }
            BytecodeCodecError::LimitExceeded(what) => {
                write!(f, "bytecode cache limit exceeded: {}", what)
            }
        }
    }
}

/// Deterministic binary serializer for `priti12` bytecode chunks (`E-08`).
#[derive(Debug, Clone, Default)]
pub struct BytecodeSerializer;

impl BytecodeSerializer {
    /// Serializes `chunks` associated with `source_hash` into a CRC-32-protected `BytecodeCacheBlob`.
    pub fn serialize(
        source_hash: SourceHash,
        chunks: &[CachedFunctionChunk],
    ) -> Result<BytecodeCacheBlob, BytecodeCodecError> {
        if chunks.len() > MAX_CACHED_CHUNKS {
            return Err(BytecodeCodecError::LimitExceeded("chunk count"));
        }

        let mut payload = Vec::with_capacity(chunks.len() * 128);
        for chunk in chunks {
            Self::write_chunk(&mut payload, chunk)?;
        }

        let payload_len = payload.len() as u32;
        let payload_crc32 = crc32_compute(&payload);
        let header = BytecodeCacheHeader {
            magic: BYTECODE_CACHE_MAGIC,
            abi_version: BYTECODE_ABI_VERSION,
            flags: 0,
            source_hash,
            chunk_count: chunks.len() as u32,
            payload_len,
            payload_crc32,
        };

        let mut bytes = Vec::with_capacity(BYTECODE_HEADER_SIZE + payload.len());
        bytes.extend_from_slice(&header.magic);
        bytes.extend_from_slice(&header.abi_version.to_le_bytes());
        bytes.extend_from_slice(&header.flags.to_le_bytes());
        bytes.extend_from_slice(&header.source_hash.0);
        bytes.extend_from_slice(&header.chunk_count.to_le_bytes());
        bytes.extend_from_slice(&header.payload_len.to_le_bytes());
        bytes.extend_from_slice(&header.payload_crc32.to_le_bytes());
        bytes.extend_from_slice(&payload);

        Ok(BytecodeCacheBlob { header, bytes })
    }

    fn write_string(buf: &mut Vec<u8>, s: &str) {
        let b = s.as_bytes();
        buf.extend_from_slice(&(b.len() as u32).to_le_bytes());
        buf.extend_from_slice(b);
    }

    fn write_chunk(
        buf: &mut Vec<u8>,
        chunk: &CachedFunctionChunk,
    ) -> Result<(), BytecodeCodecError> {
        if chunk.ops.len() > MAX_CACHED_OPS_PER_CHUNK {
            return Err(BytecodeCodecError::LimitExceeded("ops per chunk"));
        }
        Self::write_string(buf, &chunk.name);
        buf.extend_from_slice(&chunk.param_count.to_le_bytes());
        buf.extend_from_slice(&chunk.local_count.to_le_bytes());
        buf.extend_from_slice(&chunk.max_stack.to_le_bytes());
        buf.extend_from_slice(&chunk.feedback_slot_count.to_le_bytes());
        let mut flags = 0u8;
        if chunk.is_strict {
            flags |= 0x01;
        }
        if chunk.is_generator {
            flags |= 0x02;
        }
        if chunk.is_async {
            flags |= 0x04;
        }
        buf.push(flags);

        // Ops
        buf.extend_from_slice(&(chunk.ops.len() as u32).to_le_bytes());
        for op in &chunk.ops {
            Self::write_op(buf, *op);
        }

        // Constants
        buf.extend_from_slice(&(chunk.constants.len() as u32).to_le_bytes());
        for c in &chunk.constants {
            Self::write_constant(buf, c);
        }

        // Shape hints
        buf.extend_from_slice(&(chunk.shape_hints.len() as u32).to_le_bytes());
        for hint in &chunk.shape_hints {
            buf.extend_from_slice(&hint.hint_id.to_le_bytes());
            buf.extend_from_slice(&hint.in_object_slots.to_le_bytes());
            buf.push(hint.element_kind.to_u8());
            buf.extend_from_slice(&(hint.property_names.len() as u32).to_le_bytes());
            for pname in &hint.property_names {
                Self::write_string(buf, pname);
            }
        }

        // Line mappings
        buf.extend_from_slice(&(chunk.line_map.len() as u32).to_le_bytes());
        for lm in &chunk.line_map {
            buf.extend_from_slice(&lm.bytecode_offset.to_le_bytes());
            buf.extend_from_slice(&lm.line.to_le_bytes());
            buf.extend_from_slice(&lm.column.to_le_bytes());
        }
        Ok(())
    }

    fn write_op(buf: &mut Vec<u8>, op: CachedOp) {
        match op {
            CachedOp::Const(idx) => {
                buf.push(0x01);
                buf.extend_from_slice(&idx.to_le_bytes());
            }
            CachedOp::Undefined => buf.push(0x02),
            CachedOp::Null => buf.push(0x03),
            CachedOp::True => buf.push(0x04),
            CachedOp::False => buf.push(0x05),
            CachedOp::Pop => buf.push(0x06),
            CachedOp::Dup => buf.push(0x07),
            CachedOp::LoadLocal(slot) => {
                buf.push(0x08);
                buf.extend_from_slice(&slot.to_le_bytes());
            }
            CachedOp::StoreLocal(slot) => {
                buf.push(0x09);
                buf.extend_from_slice(&slot.to_le_bytes());
            }
            CachedOp::LoadGlobal {
                name_const,
                ic_slot,
            } => {
                buf.push(0x0A);
                buf.extend_from_slice(&name_const.to_le_bytes());
                buf.extend_from_slice(&ic_slot.to_le_bytes());
            }
            CachedOp::StoreGlobal {
                name_const,
                ic_slot,
            } => {
                buf.push(0x0B);
                buf.extend_from_slice(&name_const.to_le_bytes());
                buf.extend_from_slice(&ic_slot.to_le_bytes());
            }
            CachedOp::GetProp {
                name_const,
                ic_slot,
            } => {
                buf.push(0x0C);
                buf.extend_from_slice(&name_const.to_le_bytes());
                buf.extend_from_slice(&ic_slot.to_le_bytes());
            }
            CachedOp::SetProp {
                name_const,
                ic_slot,
            } => {
                buf.push(0x0D);
                buf.extend_from_slice(&name_const.to_le_bytes());
                buf.extend_from_slice(&ic_slot.to_le_bytes());
            }
            CachedOp::GetElem { ic_slot } => {
                buf.push(0x0E);
                buf.extend_from_slice(&ic_slot.to_le_bytes());
            }
            CachedOp::SetElem { ic_slot } => {
                buf.push(0x0F);
                buf.extend_from_slice(&ic_slot.to_le_bytes());
            }
            CachedOp::Add { fb_slot } => {
                buf.push(0x10);
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::Sub { fb_slot } => {
                buf.push(0x11);
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::Mul { fb_slot } => {
                buf.push(0x12);
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::Div { fb_slot } => {
                buf.push(0x13);
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::StrictEq { fb_slot } => {
                buf.push(0x14);
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::LessThan { fb_slot } => {
                buf.push(0x15);
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::Jump(target) => {
                buf.push(0x16);
                buf.extend_from_slice(&target.to_le_bytes());
            }
            CachedOp::JumpIfFalse { target, fb_slot } => {
                buf.push(0x17);
                buf.extend_from_slice(&target.to_le_bytes());
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::LoopBackedge {
                header_offset,
                fb_slot,
            } => {
                buf.push(0x18);
                buf.extend_from_slice(&header_offset.to_le_bytes());
                buf.extend_from_slice(&fb_slot.to_le_bytes());
            }
            CachedOp::Call { arg_count, ic_slot } => {
                buf.push(0x19);
                buf.push(arg_count);
                buf.extend_from_slice(&ic_slot.to_le_bytes());
            }
            CachedOp::NewObject { shape_hint_idx } => {
                buf.push(0x1A);
                buf.extend_from_slice(&shape_hint_idx.to_le_bytes());
            }
            CachedOp::NewArray {
                elem_kind,
                initial_len,
            } => {
                buf.push(0x1B);
                buf.push(elem_kind);
                buf.extend_from_slice(&initial_len.to_le_bytes());
            }
            CachedOp::Return => buf.push(0x1C),
        }
    }

    fn write_constant(buf: &mut Vec<u8>, c: &CachedConstant) {
        match c {
            CachedConstant::Undefined => buf.push(0x01),
            CachedConstant::Null => buf.push(0x02),
            CachedConstant::Bool(b) => {
                buf.push(0x03);
                buf.push(if *b { 1 } else { 0 });
            }
            CachedConstant::Int32(v) => {
                buf.push(0x04);
                buf.extend_from_slice(&v.to_le_bytes());
            }
            CachedConstant::Float64(v) => {
                buf.push(0x05);
                // Canonicalize NaN bit pattern for deterministic output.
                let bits = if v.is_nan() {
                    0x7ff8_0000_0000_0000u64
                } else {
                    v.to_bits()
                };
                buf.extend_from_slice(&bits.to_le_bytes());
            }
            CachedConstant::String(s) => {
                buf.push(0x06);
                Self::write_string(buf, s);
            }
            CachedConstant::RegExp { pattern, flags } => {
                buf.push(0x07);
                Self::write_string(buf, pattern);
                Self::write_string(buf, flags);
            }
            CachedConstant::NestedChunk(idx) => {
                buf.push(0x08);
                buf.extend_from_slice(&idx.to_le_bytes());
            }
        }
    }
}

/// Bounds-checked binary deserializer with magic, ABI, SHA-256, and CRC-32 validation (`E-08`).
#[derive(Debug, Clone, Default)]
pub struct BytecodeDeserializer;

struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], BytecodeCodecError> {
        if self.remaining() < n {
            return Err(BytecodeCodecError::UnexpectedEof);
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, BytecodeCodecError> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, BytecodeCodecError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, BytecodeCodecError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, BytecodeCodecError> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, BytecodeCodecError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_string(&mut self) -> Result<String, BytecodeCodecError> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| BytecodeCodecError::InvalidUtf8)
    }
}

impl BytecodeDeserializer {
    /// Parses and validates only the header + CRC-32 checksum without decoding chunks.
    pub fn validate_header(
        raw: &[u8],
        expected_source_hash: Option<SourceHash>,
    ) -> Result<BytecodeCacheHeader, BytecodeCodecError> {
        if raw.len() < BYTECODE_HEADER_SIZE {
            return Err(BytecodeCodecError::UnexpectedEof);
        }
        let mut cur = ByteCursor::new(raw);
        let magic_slice = cur.read_bytes(8)?;
        let mut magic = [0u8; 8];
        magic.copy_from_slice(magic_slice);
        if magic != BYTECODE_CACHE_MAGIC {
            return Err(BytecodeCodecError::InvalidMagic);
        }
        let abi_version = cur.read_u32()?;
        if abi_version != BYTECODE_ABI_VERSION {
            return Err(BytecodeCodecError::AbiVersionMismatch {
                expected: BYTECODE_ABI_VERSION,
                found: abi_version,
            });
        }
        let flags = cur.read_u32()?;
        let hash_slice = cur.read_bytes(32)?;
        let mut hash_arr = [0u8; 32];
        hash_arr.copy_from_slice(hash_slice);
        let source_hash = SourceHash(hash_arr);
        if let Some(expected) = expected_source_hash {
            if expected != source_hash {
                return Err(BytecodeCodecError::SourceHashMismatch);
            }
        }
        let chunk_count = cur.read_u32()?;
        if (chunk_count as usize) > MAX_CACHED_CHUNKS {
            return Err(BytecodeCodecError::LimitExceeded("chunk count"));
        }
        let payload_len = cur.read_u32()?;
        let payload_crc32 = cur.read_u32()?;

        let expected_total = BYTECODE_HEADER_SIZE + (payload_len as usize);
        if raw.len() < expected_total {
            return Err(BytecodeCodecError::UnexpectedEof);
        }
        if raw.len() > expected_total {
            return Err(BytecodeCodecError::TrailingBytes(raw.len() - expected_total));
        }

        let payload = &raw[BYTECODE_HEADER_SIZE..expected_total];
        let actual_crc = crc32_compute(payload);
        if actual_crc != payload_crc32 {
            return Err(BytecodeCodecError::ChecksumMismatch {
                expected: payload_crc32,
                actual: actual_crc,
            });
        }

        Ok(BytecodeCacheHeader {
            magic,
            abi_version,
            flags,
            source_hash,
            chunk_count,
            payload_len,
            payload_crc32,
        })
    }

    /// Validates and deserializes a complete `BytecodeCacheBlob` byte slice.
    pub fn deserialize(
        raw: &[u8],
        expected_source_hash: Option<SourceHash>,
    ) -> Result<(BytecodeCacheHeader, Vec<CachedFunctionChunk>), BytecodeCodecError> {
        let header = Self::validate_header(raw, expected_source_hash)?;
        let payload = &raw[BYTECODE_HEADER_SIZE..BYTECODE_HEADER_SIZE + header.payload_len as usize];
        let mut cur = ByteCursor::new(payload);
        let mut chunks = Vec::with_capacity(header.chunk_count as usize);
        for _ in 0..header.chunk_count {
            chunks.push(Self::read_chunk(&mut cur)?);
        }
        if cur.remaining() > 0 {
            return Err(BytecodeCodecError::TrailingBytes(cur.remaining()));
        }
        Ok((header, chunks))
    }

    fn read_chunk(cur: &mut ByteCursor<'_>) -> Result<CachedFunctionChunk, BytecodeCodecError> {
        let name = cur.read_string()?;
        let param_count = cur.read_u16()?;
        let local_count = cur.read_u16()?;
        let max_stack = cur.read_u16()?;
        let feedback_slot_count = cur.read_u16()?;
        let flags = cur.read_u8()?;

        let op_count = cur.read_u32()? as usize;
        if op_count > MAX_CACHED_OPS_PER_CHUNK {
            return Err(BytecodeCodecError::LimitExceeded("ops per chunk"));
        }
        let mut ops = Vec::with_capacity(op_count);
        for _ in 0..op_count {
            ops.push(Self::read_op(cur)?);
        }

        let const_count = cur.read_u32()? as usize;
        let mut constants = Vec::with_capacity(const_count);
        for _ in 0..const_count {
            constants.push(Self::read_constant(cur)?);
        }

        let hint_count = cur.read_u32()? as usize;
        let mut shape_hints = Vec::with_capacity(hint_count);
        for _ in 0..hint_count {
            let hint_id = cur.read_u32()?;
            let in_object_slots = cur.read_u16()?;
            let ek_byte = cur.read_u8()?;
            let element_kind = ElementKind::from_u8(ek_byte).ok_or(BytecodeCodecError::InvalidTag {
                context: "element_kind",
                tag: ek_byte,
            })?;
            let prop_count = cur.read_u32()? as usize;
            let mut property_names = Vec::with_capacity(prop_count);
            for _ in 0..prop_count {
                property_names.push(cur.read_string()?);
            }
            shape_hints.push(ShapeHint {
                hint_id,
                property_names,
                in_object_slots,
                element_kind,
            });
        }

        let lm_count = cur.read_u32()? as usize;
        let mut line_map = Vec::with_capacity(lm_count);
        for _ in 0..lm_count {
            let bytecode_offset = cur.read_u32()?;
            let line = cur.read_u32()?;
            let column = cur.read_u32()?;
            line_map.push(LineMappingEntry {
                bytecode_offset,
                line,
                column,
            });
        }

        Ok(CachedFunctionChunk {
            name,
            param_count,
            local_count,
            max_stack,
            feedback_slot_count,
            is_strict: (flags & 0x01) != 0,
            is_generator: (flags & 0x02) != 0,
            is_async: (flags & 0x04) != 0,
            ops,
            constants,
            shape_hints,
            line_map,
        })
    }

    fn read_op(cur: &mut ByteCursor<'_>) -> Result<CachedOp, BytecodeCodecError> {
        let tag = cur.read_u8()?;
        match tag {
            0x01 => Ok(CachedOp::Const(cur.read_u32()?)),
            0x02 => Ok(CachedOp::Undefined),
            0x03 => Ok(CachedOp::Null),
            0x04 => Ok(CachedOp::True),
            0x05 => Ok(CachedOp::False),
            0x06 => Ok(CachedOp::Pop),
            0x07 => Ok(CachedOp::Dup),
            0x08 => Ok(CachedOp::LoadLocal(cur.read_u16()?)),
            0x09 => Ok(CachedOp::StoreLocal(cur.read_u16()?)),
            0x0A => Ok(CachedOp::LoadGlobal {
                name_const: cur.read_u32()?,
                ic_slot: cur.read_u16()?,
            }),
            0x0B => Ok(CachedOp::StoreGlobal {
                name_const: cur.read_u32()?,
                ic_slot: cur.read_u16()?,
            }),
            0x0C => Ok(CachedOp::GetProp {
                name_const: cur.read_u32()?,
                ic_slot: cur.read_u16()?,
            }),
            0x0D => Ok(CachedOp::SetProp {
                name_const: cur.read_u32()?,
                ic_slot: cur.read_u16()?,
            }),
            0x0E => Ok(CachedOp::GetElem {
                ic_slot: cur.read_u16()?,
            }),
            0x0F => Ok(CachedOp::SetElem {
                ic_slot: cur.read_u16()?,
            }),
            0x10 => Ok(CachedOp::Add {
                fb_slot: cur.read_u16()?,
            }),
            0x11 => Ok(CachedOp::Sub {
                fb_slot: cur.read_u16()?,
            }),
            0x12 => Ok(CachedOp::Mul {
                fb_slot: cur.read_u16()?,
            }),
            0x13 => Ok(CachedOp::Div {
                fb_slot: cur.read_u16()?,
            }),
            0x14 => Ok(CachedOp::StrictEq {
                fb_slot: cur.read_u16()?,
            }),
            0x15 => Ok(CachedOp::LessThan {
                fb_slot: cur.read_u16()?,
            }),
            0x16 => Ok(CachedOp::Jump(cur.read_u32()?)),
            0x17 => Ok(CachedOp::JumpIfFalse {
                target: cur.read_u32()?,
                fb_slot: cur.read_u16()?,
            }),
            0x18 => Ok(CachedOp::LoopBackedge {
                header_offset: cur.read_u32()?,
                fb_slot: cur.read_u16()?,
            }),
            0x19 => Ok(CachedOp::Call {
                arg_count: cur.read_u8()?,
                ic_slot: cur.read_u16()?,
            }),
            0x1A => Ok(CachedOp::NewObject {
                shape_hint_idx: cur.read_u16()?,
            }),
            0x1B => Ok(CachedOp::NewArray {
                elem_kind: cur.read_u8()?,
                initial_len: cur.read_u16()?,
            }),
            0x1C => Ok(CachedOp::Return),
            _ => Err(BytecodeCodecError::InvalidTag {
                context: "CachedOp",
                tag,
            }),
        }
    }

    fn read_constant(cur: &mut ByteCursor<'_>) -> Result<CachedConstant, BytecodeCodecError> {
        let tag = cur.read_u8()?;
        match tag {
            0x01 => Ok(CachedConstant::Undefined),
            0x02 => Ok(CachedConstant::Null),
            0x03 => Ok(CachedConstant::Bool(cur.read_u8()? != 0)),
            0x04 => Ok(CachedConstant::Int32(cur.read_i32()?)),
            0x05 => Ok(CachedConstant::Float64(f64::from_bits(cur.read_u64()?))),
            0x06 => Ok(CachedConstant::String(cur.read_string()?)),
            0x07 => Ok(CachedConstant::RegExp {
                pattern: cur.read_string()?,
                flags: cur.read_string()?,
            }),
            0x08 => Ok(CachedConstant::NestedChunk(cur.read_u32()?)),
            _ => Err(BytecodeCodecError::InvalidTag {
                context: "CachedConstant",
                tag,
            }),
        }
    }
}

// ============================================================================
// SECTION 5: E-09..E-12 — SPECULATIVE TYPE PROFILER & OSR LOOP TIER-UP
// ============================================================================

/// Compact bitflags representing runtime JavaScript value types observed at a bytecode site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ObservedTypes(pub u16);

impl ObservedTypes {
    pub const NONE: ObservedTypes = ObservedTypes(0);
    pub const INT32: ObservedTypes = ObservedTypes(1 << 0);
    pub const NUMBER: ObservedTypes = ObservedTypes(1 << 1);
    pub const STRING: ObservedTypes = ObservedTypes(1 << 2);
    pub const BOOLEAN: ObservedTypes = ObservedTypes(1 << 3);
    pub const NULL: ObservedTypes = ObservedTypes(1 << 4);
    pub const UNDEFINED: ObservedTypes = ObservedTypes(1 << 5);
    pub const OBJECT: ObservedTypes = ObservedTypes(1 << 6);
    pub const FUNCTION: ObservedTypes = ObservedTypes(1 << 7);
    pub const BIGINT: ObservedTypes = ObservedTypes(1 << 8);
    pub const SYMBOL: ObservedTypes = ObservedTypes(1 << 9);

    /// Returns the union of `self` and `other`.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        ObservedTypes(self.0 | other.0)
    }

    /// Returns the intersection of `self` and `other`.
    #[inline]
    pub const fn intersect(self, other: Self) -> Self {
        ObservedTypes(self.0 & other.0)
    }

    /// Returns `true` if `self` contains all bits in `other`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if no types have been observed yet.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns the number of distinct type categories observed.
    #[inline]
    pub const fn type_count(self) -> u32 {
        self.0.count_ones()
    }

    /// Records a `JsVal` observation into this bitset.
    #[inline]
    pub fn record_val(&mut self, val: &JsVal) {
        self.0 |= val.observed_type().0;
    }

    /// Returns `true` if only `INT32` has been observed.
    #[inline]
    pub const fn is_monomorphic_int32(self) -> bool {
        self.0 == Self::INT32.0
    }

    /// Returns `true` if only numeric types (`INT32` and/or `NUMBER`) have been observed.
    #[inline]
    pub const fn is_numeric_only(self) -> bool {
        self.0 != 0 && (self.0 & !(Self::INT32.0 | Self::NUMBER.0)) == 0
    }

    /// Returns `true` if only `STRING` has been observed.
    #[inline]
    pub const fn is_string_only(self) -> bool {
        self.0 == Self::STRING.0
    }

    /// Returns `true` if only `OBJECT` or `FUNCTION` has been observed.
    #[inline]
    pub const fn is_object_like_only(self) -> bool {
        self.0 != 0 && (self.0 & !(Self::OBJECT.0 | Self::FUNCTION.0)) == 0
    }

    /// Returns `true` if only `BOOLEAN` has been observed.
    #[inline]
    pub const fn is_boolean_only(self) -> bool {
        self.0 == Self::BOOLEAN.0
    }

    /// Returns a speculation hint summarizing the best Tier-2 specialization.
    pub fn specialization_hint(self) -> SpeculationHint {
        if self.is_empty() {
            SpeculationHint::Uninitialized
        } else if self.is_monomorphic_int32() {
            SpeculationHint::SignedInt32
        } else if self.is_numeric_only() {
            SpeculationHint::Float64
        } else if self.is_string_only() {
            SpeculationHint::String
        } else if self.is_boolean_only() {
            SpeculationHint::Boolean
        } else if self.is_object_like_only() {
            SpeculationHint::HeapObject
        } else {
            SpeculationHint::Generic
        }
    }
}

/// Speculative type specialization selected by the Tier-2 optimizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpeculationHint {
    Uninitialized,
    SignedInt32,
    Float64,
    String,
    Boolean,
    HeapObject,
    Generic,
}

/// Kind of bytecode site tracked by a `FeedbackSlot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FeedbackSlotKind {
    BinaryOp,
    CompareOp,
    LoadProperty,
    StoreProperty,
    LoadElement,
    StoreElement,
    Call,
    Branch,
    LoopBackedge,
}

/// Per-bytecode-offset type & branch profiler slot (`E-09`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackSlot {
    pub slot_id: u32,
    pub bytecode_offset: u32,
    pub kind: FeedbackSlotKind,
    pub lhs_types: ObservedTypes,
    pub rhs_types: ObservedTypes,
    pub result_types: ObservedTypes,
    pub execution_count: u64,
    pub taken_count: u64,
    pub not_taken_count: u64,
    pub overflow_observed: bool,
    pub div_by_zero_observed: bool,
}

impl FeedbackSlot {
    /// Creates a fresh feedback slot.
    pub fn new(slot_id: u32, bytecode_offset: u32, kind: FeedbackSlotKind) -> Self {
        Self {
            slot_id,
            bytecode_offset,
            kind,
            lhs_types: ObservedTypes::NONE,
            rhs_types: ObservedTypes::NONE,
            result_types: ObservedTypes::NONE,
            execution_count: 0,
            taken_count: 0,
            not_taken_count: 0,
            overflow_observed: false,
            div_by_zero_observed: false,
        }
    }

    /// Records a binary or comparison operation observation.
    pub fn record_binary(&mut self, lhs: ObservedTypes, rhs: ObservedTypes, result: ObservedTypes) {
        self.lhs_types = self.lhs_types.union(lhs);
        self.rhs_types = self.rhs_types.union(rhs);
        self.result_types = self.result_types.union(result);
        self.execution_count += 1;
    }

    /// Records a unary/load/store value observation.
    pub fn record_value(&mut self, val_type: ObservedTypes) {
        self.result_types = self.result_types.union(val_type);
        self.execution_count += 1;
    }

    /// Records a conditional branch outcome.
    pub fn record_branch(&mut self, taken: bool) {
        self.execution_count += 1;
        if taken {
            self.taken_count += 1;
        } else {
            self.not_taken_count += 1;
        }
    }

    /// Returns the empirical branch-taken probability in `[0.0, 1.0]`.
    pub fn taken_probability(&self) -> f64 {
        let total = self.taken_count + self.not_taken_count;
        if total == 0 {
            0.5
        } else {
            self.taken_count as f64 / total as f64
        }
    }

    /// Returns `true` if this binary slot can be lowered to unchecked Int32 arithmetic with
    /// an overflow guard.
    pub fn can_specialize_int32(&self) -> bool {
        self.execution_count > 0
            && !self.overflow_observed
            && !self.div_by_zero_observed
            && self.lhs_types.is_monomorphic_int32()
            && self.rhs_types.is_monomorphic_int32()
    }

    /// Returns `true` if this slot has stable monomorphic or numeric-only type feedback.
    pub fn is_type_stable(&self) -> bool {
        if self.execution_count == 0 {
            return false;
        }
        match self.kind {
            FeedbackSlotKind::BinaryOp | FeedbackSlotKind::CompareOp => {
                (self.lhs_types.is_numeric_only() && self.rhs_types.is_numeric_only())
                    || (self.lhs_types.is_string_only() && self.rhs_types.is_string_only())
            }
            FeedbackSlotKind::Branch | FeedbackSlotKind::LoopBackedge => true,
            _ => self.result_types.type_count() <= 2,
        }
    }
}

/// Function-level vector of `FeedbackSlot`s collected during Tier-0 / Tier-1 execution (`E-09`).
#[derive(Debug, Clone)]
pub struct TypeFeedbackVector {
    pub fn_id: u32,
    pub slots: Vec<FeedbackSlot>,
    offset_to_slot: HashMap<u32, usize>,
    pub invocation_count: u64,
    pub total_backedge_count: u64,
    pub loop_backedges: HashMap<u32, u64>,
}

impl TypeFeedbackVector {
    /// Creates an empty feedback vector for `fn_id`.
    pub fn new(fn_id: u32) -> Self {
        Self {
            fn_id,
            slots: Vec::new(),
            offset_to_slot: HashMap::new(),
            invocation_count: 0,
            total_backedge_count: 0,
            loop_backedges: HashMap::new(),
        }
    }

    /// Allocates and registers a `FeedbackSlot` at `bytecode_offset`.
    pub fn add_slot(&mut self, bytecode_offset: u32, kind: FeedbackSlotKind) -> u32 {
        if let Some(&idx) = self.offset_to_slot.get(&bytecode_offset) {
            return self.slots[idx].slot_id;
        }
        let slot_id = self.slots.len() as u32;
        self.slots
            .push(FeedbackSlot::new(slot_id, bytecode_offset, kind));
        self.offset_to_slot.insert(bytecode_offset, slot_id as usize);
        slot_id
    }

    /// Returns the slot at `bytecode_offset`, if registered.
    pub fn slot_at_offset(&self, bytecode_offset: u32) -> Option<&FeedbackSlot> {
        self.offset_to_slot
            .get(&bytecode_offset)
            .and_then(|&idx| self.slots.get(idx))
    }

    /// Returns a mutable reference to the slot at `bytecode_offset`.
    pub fn slot_at_offset_mut(&mut self, bytecode_offset: u32) -> Option<&mut FeedbackSlot> {
        let idx = *self.offset_to_slot.get(&bytecode_offset)?;
        self.slots.get_mut(idx)
    }

    /// Records a binary operation observation at `bytecode_offset` (auto-creating the slot).
    pub fn record_binary_op(
        &mut self,
        bytecode_offset: u32,
        lhs: ObservedTypes,
        rhs: ObservedTypes,
        result: ObservedTypes,
    ) {
        let slot_id = self.add_slot(bytecode_offset, FeedbackSlotKind::BinaryOp);
        self.slots[slot_id as usize].record_binary(lhs, rhs, result);
    }

    /// Records a value type observation at `bytecode_offset`.
    pub fn record_value(
        &mut self,
        bytecode_offset: u32,
        kind: FeedbackSlotKind,
        val_type: ObservedTypes,
    ) {
        let slot_id = self.add_slot(bytecode_offset, kind);
        self.slots[slot_id as usize].record_value(val_type);
    }

    /// Records a branch taken/not-taken outcome at `bytecode_offset`.
    pub fn record_branch(&mut self, bytecode_offset: u32, taken: bool) {
        let slot_id = self.add_slot(bytecode_offset, FeedbackSlotKind::Branch);
        self.slots[slot_id as usize].record_branch(taken);
    }

    /// Records a function invocation.
    pub fn record_invocation(&mut self) -> u64 {
        self.invocation_count += 1;
        self.invocation_count
    }

    /// Records a loop backedge iteration targeting `loop_header_offset`.
    pub fn record_backedge(&mut self, loop_header_offset: u32) -> u64 {
        self.total_backedge_count += 1;
        let entry = self.loop_backedges.entry(loop_header_offset).or_insert(0);
        *entry += 1;
        let count = *entry;
        let slot_id = self.add_slot(loop_header_offset, FeedbackSlotKind::LoopBackedge);
        self.slots[slot_id as usize].execution_count = count;
        count
    }

    /// Returns the iteration count for a specific loop header.
    pub fn loop_backedge_count(&self, loop_header_offset: u32) -> u64 {
        self.loop_backedges
            .get(&loop_header_offset)
            .copied()
            .unwrap_or(0)
    }

    /// Computes a normalized type-stability score in `[0.0, 1.0]` across executed slots.
    pub fn type_stability_score(&self) -> f64 {
        let executed: Vec<&FeedbackSlot> = self
            .slots
            .iter()
            .filter(|s| s.execution_count > 0)
            .collect();
        if executed.is_empty() {
            return 1.0;
        }
        let stable = executed.iter().filter(|s| s.is_type_stable()).count();
        stable as f64 / executed.len() as f64
    }

    /// Returns all loop header offsets whose backedge count meets or exceeds `threshold`.
    pub fn hot_loop_headers(&self, threshold: u64) -> Vec<(u32, u64)> {
        let mut hot: Vec<(u32, u64)> = self
            .loop_backedges
            .iter()
            .filter(|&(_, &cnt)| cnt >= threshold)
            .map(|(&off, &cnt)| (off, cnt))
            .collect();
        hot.sort_by_key(|&(off, _)| off);
        hot
    }

    /// Clears collected type bits after a major deoptimization while keeping slot structure.
    pub fn reset_type_feedback(&mut self) {
        for slot in &mut self.slots {
            slot.lhs_types = ObservedTypes::NONE;
            slot.rhs_types = ObservedTypes::NONE;
            slot.result_types = ObservedTypes::NONE;
            slot.execution_count = 0;
            slot.taken_count = 0;
            slot.not_taken_count = 0;
            slot.overflow_observed = false;
            slot.div_by_zero_observed = false;
        }
    }
}

/// Execution tiers managed by `TierUpController` (`E-10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ExecutionTier {
    /// Bytecode interpreter collecting initial feedback.
    Tier0Interpreter,
    /// Fast non-optimizing baseline JIT with inline caches.
    Tier1BaselineJit,
    /// Speculative optimizing JIT (escape analysis, type specialization, OSR).
    Tier2OptimizingJit,
}

/// Root cause of a speculative deoptimization event (`E-11`, `E-12`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeoptReason {
    TypeGuardFailed,
    ShapeMismatch,
    SmiOverflow,
    DivisionByZero,
    OutOfBounds,
    HoleyElementEncountered,
    PrototypeInvalidated,
    StackOverflow,
    InsufficientTypeFeedback,
    SpeculativeCallTargetMismatch,
    MapDeprecated,
}

/// Recorded deoptimization telemetry event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeoptEvent {
    pub fn_id: u32,
    pub bytecode_offset: u32,
    pub reason: DeoptReason,
    pub from_tier: ExecutionTier,
    pub to_tier: ExecutionTier,
    pub materialized_objects: u32,
    pub sequence_num: u64,
}

/// On-Stack Replacement (OSR) entry point descriptor for mid-loop tier-up (`E-10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsrEntryDescriptor {
    pub entry_id: u32,
    pub fn_id: u32,
    pub loop_header_offset: u32,
    pub from_tier: ExecutionTier,
    pub target_tier: ExecutionTier,
    pub live_local_types: Vec<(u16, ObservedTypes)>,
    pub stack_depth: u16,
    pub active: bool,
}

/// Configurable thresholds and bailout caps for `TierUpController`.
#[derive(Debug, Clone, PartialEq)]
pub struct TierUpPolicy {
    pub tier1_invocation_threshold: u64,
    pub tier2_invocation_threshold: u64,
    pub tier1_osr_backedge_threshold: u64,
    pub tier2_osr_backedge_threshold: u64,
    pub max_deopts_before_bailout: u32,
    pub max_deopts_per_reason: u32,
    pub cooldown_invocations_after_deopt: u64,
    pub min_type_stability_for_tier2: f64,
}

impl Default for TierUpPolicy {
    fn default() -> Self {
        Self {
            tier1_invocation_threshold: 50,
            tier2_invocation_threshold: 500,
            tier1_osr_backedge_threshold: 200,
            tier2_osr_backedge_threshold: 2_000,
            max_deopts_before_bailout: 6,
            max_deopts_per_reason: 3,
            cooldown_invocations_after_deopt: 25,
            min_type_stability_for_tier2: 0.70,
        }
    }
}

/// Decision returned by `TierUpController` on function entry or loop backedge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TierUpDecision {
    Stay(ExecutionTier),
    TierUpFunction {
        from: ExecutionTier,
        to: ExecutionTier,
    },
    OsrLoopEntry(OsrEntryDescriptor),
    BailedOut {
        reason: DeoptReason,
        total_deopts: u32,
    },
}

/// Per-function compilation & deoptimization tracking state.
#[derive(Debug, Clone)]
pub struct FunctionTierState {
    pub fn_id: u32,
    pub current_tier: ExecutionTier,
    pub total_deopts: u32,
    pub deopts_by_reason: HashMap<DeoptReason, u32>,
    pub bailed_out: bool,
    pub bailout_reason: Option<DeoptReason>,
    pub cooldown_until_invocation: u64,
    pub tier_up_count: u32,
    pub osr_entries: HashMap<u32, OsrEntryDescriptor>,
}

impl FunctionTierState {
    fn new(fn_id: u32) -> Self {
        Self {
            fn_id,
            current_tier: ExecutionTier::Tier0Interpreter,
            total_deopts: 0,
            deopts_by_reason: HashMap::new(),
            bailed_out: false,
            bailout_reason: None,
            cooldown_until_invocation: 0,
            tier_up_count: 0,
            osr_entries: HashMap::new(),
        }
    }
}

/// Aggregate telemetry for `TierUpController`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TierUpStats {
    pub tracked_functions: usize,
    pub tier1_compilations: u64,
    pub tier2_compilations: u64,
    pub osr_entries_created: u64,
    pub total_deopts: u64,
    pub bailed_out_functions: usize,
}

/// Coordinates Tier-0 -> Tier-1 -> Tier-2 compilation, OSR loop entry descriptors,
/// and deoptimization bailout caps to prevent deopt loops (`E-10..E-12`).
#[derive(Debug, Clone)]
pub struct TierUpController {
    pub policy: TierUpPolicy,
    states: HashMap<u32, FunctionTierState>,
    deopt_history: Vec<DeoptEvent>,
    next_osr_entry_id: u32,
    next_deopt_seq: u64,
    stats: TierUpStats,
}

impl TierUpController {
    /// Creates a `TierUpController` with the default `TierUpPolicy`.
    pub fn new() -> Self {
        Self::with_policy(TierUpPolicy::default())
    }

    /// Creates a `TierUpController` with a custom `TierUpPolicy`.
    pub fn with_policy(policy: TierUpPolicy) -> Self {
        Self {
            policy,
            states: HashMap::new(),
            deopt_history: Vec::new(),
            next_osr_entry_id: 1,
            next_deopt_seq: 1,
            stats: TierUpStats::default(),
        }
    }

    /// Returns the current `ExecutionTier` for `fn_id`.
    pub fn current_tier(&self, fn_id: u32) -> ExecutionTier {
        self.states
            .get(&fn_id)
            .map(|s| s.current_tier)
            .unwrap_or(ExecutionTier::Tier0Interpreter)
    }

    /// Returns the `FunctionTierState` for `fn_id`, if tracked.
    pub fn function_state(&self, fn_id: u32) -> Option<&FunctionTierState> {
        self.states.get(&fn_id)
    }

    /// Evaluates whether `fn_id` should tier up at function entry.
    pub fn evaluate_function_entry(
        &mut self,
        fn_id: u32,
        feedback: &TypeFeedbackVector,
    ) -> TierUpDecision {
        self.states
            .entry(fn_id)
            .or_insert_with(|| FunctionTierState::new(fn_id));
        self.stats.tracked_functions = self.states.len();
        let state = self.states.get_mut(&fn_id).expect("inserted above");

        if state.bailed_out {
            return TierUpDecision::BailedOut {
                reason: state
                    .bailout_reason
                    .unwrap_or(DeoptReason::TypeGuardFailed),
                total_deopts: state.total_deopts,
            };
        }

        if feedback.invocation_count < state.cooldown_until_invocation {
            return TierUpDecision::Stay(state.current_tier);
        }

        match state.current_tier {
            ExecutionTier::Tier0Interpreter => {
                if feedback.invocation_count >= self.policy.tier1_invocation_threshold {
                    state.current_tier = ExecutionTier::Tier1BaselineJit;
                    state.tier_up_count += 1;
                    self.stats.tier1_compilations += 1;
                    return TierUpDecision::TierUpFunction {
                        from: ExecutionTier::Tier0Interpreter,
                        to: ExecutionTier::Tier1BaselineJit,
                    };
                }
            }
            ExecutionTier::Tier1BaselineJit => {
                if feedback.invocation_count >= self.policy.tier2_invocation_threshold
                    && feedback.type_stability_score() >= self.policy.min_type_stability_for_tier2
                {
                    state.current_tier = ExecutionTier::Tier2OptimizingJit;
                    state.tier_up_count += 1;
                    self.stats.tier2_compilations += 1;
                    return TierUpDecision::TierUpFunction {
                        from: ExecutionTier::Tier1BaselineJit,
                        to: ExecutionTier::Tier2OptimizingJit,
                    };
                }
            }
            ExecutionTier::Tier2OptimizingJit => {}
        }

        TierUpDecision::Stay(state.current_tier)
    }

    /// Evaluates whether a hot loop backedge at `loop_header_offset` should trigger OSR tier-up.
    pub fn evaluate_loop_backedge(
        &mut self,
        fn_id: u32,
        loop_header_offset: u32,
        feedback: &TypeFeedbackVector,
        live_local_types: &[(u16, ObservedTypes)],
        stack_depth: u16,
    ) -> TierUpDecision {
        self.states
            .entry(fn_id)
            .or_insert_with(|| FunctionTierState::new(fn_id));
        self.stats.tracked_functions = self.states.len();
        let state = self.states.get_mut(&fn_id).expect("inserted above");

        if state.bailed_out {
            return TierUpDecision::BailedOut {
                reason: state
                    .bailout_reason
                    .unwrap_or(DeoptReason::TypeGuardFailed),
                total_deopts: state.total_deopts,
            };
        }

        let backedges = feedback.loop_backedge_count(loop_header_offset);
        let desired_tier = match state.current_tier {
            ExecutionTier::Tier0Interpreter => {
                if backedges >= self.policy.tier2_osr_backedge_threshold
                    && feedback.type_stability_score() >= self.policy.min_type_stability_for_tier2
                {
                    Some(ExecutionTier::Tier2OptimizingJit)
                } else if backedges >= self.policy.tier1_osr_backedge_threshold {
                    Some(ExecutionTier::Tier1BaselineJit)
                } else {
                    None
                }
            }
            ExecutionTier::Tier1BaselineJit => {
                if backedges >= self.policy.tier2_osr_backedge_threshold
                    && feedback.type_stability_score() >= self.policy.min_type_stability_for_tier2
                {
                    Some(ExecutionTier::Tier2OptimizingJit)
                } else {
                    None
                }
            }
            ExecutionTier::Tier2OptimizingJit => None,
        };

        if let Some(target_tier) = desired_tier {
            // Reuse existing active OSR entry if already compiled for this header & tier.
            if let Some(existing) = state.osr_entries.get(&loop_header_offset) {
                if existing.active && existing.target_tier >= target_tier {
                    return TierUpDecision::Stay(state.current_tier);
                }
            }

            let entry_id = self.next_osr_entry_id;
            self.next_osr_entry_id += 1;
            let from_tier = state.current_tier;
            let desc = OsrEntryDescriptor {
                entry_id,
                fn_id,
                loop_header_offset,
                from_tier,
                target_tier,
                live_local_types: live_local_types.to_vec(),
                stack_depth,
                active: true,
            };
            state.osr_entries.insert(loop_header_offset, desc.clone());
            state.current_tier = target_tier;
            state.tier_up_count += 1;
            self.stats.osr_entries_created += 1;
            match target_tier {
                ExecutionTier::Tier1BaselineJit => self.stats.tier1_compilations += 1,
                ExecutionTier::Tier2OptimizingJit => self.stats.tier2_compilations += 1,
                ExecutionTier::Tier0Interpreter => {}
            }
            return TierUpDecision::OsrLoopEntry(desc);
        }

        TierUpDecision::Stay(state.current_tier)
    }

    /// Records a deoptimization event for `fn_id`, tiers down, applies cooldown, and
    /// permanently bails out from Tier-2 if deopt limits are reached (`E-12`).
    pub fn record_deopt(
        &mut self,
        fn_id: u32,
        bytecode_offset: u32,
        reason: DeoptReason,
        current_invocations: u64,
        materialized_objects: u32,
    ) -> ExecutionTier {
        self.states
            .entry(fn_id)
            .or_insert_with(|| FunctionTierState::new(fn_id));
        self.stats.tracked_functions = self.states.len();
        let state = self.states.get_mut(&fn_id).expect("inserted above");

        let from_tier = state.current_tier;
        state.total_deopts += 1;
        let reason_count = state.deopts_by_reason.entry(reason).or_insert(0);
        *reason_count += 1;

        // Invalidate OSR entries on deopt so stale speculative loop code isn't re-entered.
        for entry in state.osr_entries.values_mut() {
            entry.active = false;
        }

        // Tier down to Tier-1 if deopting from Tier-2, or Tier-0 otherwise.
        let to_tier = match from_tier {
            ExecutionTier::Tier2OptimizingJit => ExecutionTier::Tier1BaselineJit,
            ExecutionTier::Tier1BaselineJit | ExecutionTier::Tier0Interpreter => {
                ExecutionTier::Tier0Interpreter
            }
        };
        state.current_tier = to_tier;
        state.cooldown_until_invocation =
            current_invocations.saturating_add(self.policy.cooldown_invocations_after_deopt);

        if state.total_deopts >= self.policy.max_deopts_before_bailout
            || *reason_count >= self.policy.max_deopts_per_reason
        {
            if !state.bailed_out {
                state.bailed_out = true;
                state.bailout_reason = Some(reason);
                self.stats.bailed_out_functions += 1;
            }
        }

        let seq = self.next_deopt_seq;
        self.next_deopt_seq += 1;
        self.deopt_history.push(DeoptEvent {
            fn_id,
            bytecode_offset,
            reason,
            from_tier,
            to_tier,
            materialized_objects,
            sequence_num: seq,
        });
        self.stats.total_deopts += 1;
        to_tier
    }

    /// Invalidates all OSR entries for `fn_id`.
    pub fn invalidate_osr_entries(&mut self, fn_id: u32) -> usize {
        let mut count = 0usize;
        if let Some(state) = self.states.get_mut(&fn_id) {
            for entry in state.osr_entries.values_mut() {
                if entry.active {
                    entry.active = false;
                    count += 1;
                }
            }
        }
        count
    }

    /// Returns the full deoptimization event log.
    pub fn deopt_history(&self) -> &[DeoptEvent] {
        &self.deopt_history
    }

    /// Returns aggregate tier-up telemetry.
    pub fn stats(&self) -> &TierUpStats {
        &self.stats
    }
}

impl Default for TierUpController {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// SECTION 6: UNIFIED PRITI12 SPECULATIVE JIT ENGINE COORDINATOR
// ============================================================================

/// Snapshot of runtime telemetry across every speculative JIT subsystem.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineDiagnostics {
    pub shape_stats: ShapeTableStats,
    pub ic_stats: IcTableStats,
    pub tier_up_stats: TierUpStats,
    pub regexp_cache_size: usize,
    pub regexp_cache_hits: u64,
    pub regexp_cache_misses: u64,
    pub regexp_fallbacks: u64,
    pub bytecode_cache_entries: usize,
    pub analyzed_escape_functions: usize,
    pub total_scalarized_allocations: usize,
}

/// Reconstructs materialized `JsObjectInstance` objects from `DeoptObjectDesc` metadata
/// when a Tier-2 speculative guard fails at a safepoint (`E-06` + `E-12`).
#[derive(Debug, Clone, Default)]
pub struct DeoptMaterializer;

impl DeoptMaterializer {
    /// Materializes all virtual objects described in `descs` using the live `vreg_values` map.
    pub fn materialize_objects(
        descs: &[DeoptObjectDesc],
        vreg_values: &HashMap<VirtualReg, JsVal>,
        shapes: &ShapeTransitionTable,
        next_obj_id: &mut u64,
    ) -> HashMap<u32, JsObjectInstance> {
        let mut alloc_to_obj_id: HashMap<u32, ObjectId> = HashMap::new();
        for d in descs {
            let oid = ObjectId(*next_obj_id);
            *next_obj_id += 1;
            alloc_to_obj_id.insert(d.alloc_id, oid);
        }

        let mut materialized: HashMap<u32, JsObjectInstance> = HashMap::new();
        for d in descs {
            let oid = alloc_to_obj_id[&d.alloc_id];
            match d.kind {
                AllocationKind::Object { shape } => {
                    let in_cap = shapes
                        .get_shape(shape)
                        .map(|n| n.in_object_capacity)
                        .unwrap_or(DEFAULT_IN_OBJECT_CAPACITY);
                    let mut obj = JsObjectInstance::new(oid, shape, in_cap);
                    for (off, _name, src) in &d.fields {
                        let val = Self::resolve_field_source(src, vreg_values, &alloc_to_obj_id);
                        let is_in = *off < in_cap;
                        obj.write_slot(*off, is_in, val);
                    }
                    materialized.insert(d.alloc_id, obj);
                }
                AllocationKind::Array { element_kind, .. } => {
                    let mut obj = JsObjectInstance::new(oid, ShapeId::EMPTY, 0);
                    obj.element_kind = element_kind;
                    for (off, _name, src) in &d.fields {
                        let val = Self::resolve_field_source(src, vreg_values, &alloc_to_obj_id);
                        obj.set_element(*off, val);
                    }
                    materialized.insert(d.alloc_id, obj);
                }
            }
        }
        materialized
    }

    fn resolve_field_source(
        src: &DeoptFieldSource,
        vreg_values: &HashMap<VirtualReg, JsVal>,
        alloc_to_obj_id: &HashMap<u32, ObjectId>,
    ) -> JsVal {
        match src {
            DeoptFieldSource::VReg(vr) => {
                vreg_values.get(vr).cloned().unwrap_or(JsVal::Undefined)
            }
            DeoptFieldSource::Constant(v) => v.clone(),
            DeoptFieldSource::NestedVirtualObject(nested_id) => alloc_to_obj_id
                .get(nested_id)
                .copied()
                .map(JsVal::Object)
                .unwrap_or(JsVal::Undefined),
        }
    }
}

/// Unified speculative optimization coordinator for `priti12` (`E-01..E-12`).
///
/// Wires together:
/// - `ShapeTransitionTable` (`E-01`, `E-02`)
/// - `InlineCacheTable` (`E-03`, `E-04`, `E-05`)
/// - `ScalarReplacementPass` (`E-06`)
/// - `RegExpDfaCache` (`E-07`)
/// - `BytecodeSerializer` / `BytecodeDeserializer` cache store (`E-08`)
/// - `TypeFeedbackVector`s & `TierUpController` (`E-09..E-12`)
#[derive(Debug, Clone)]
pub struct PritiJitSpecEngine {
    pub shapes: ShapeTransitionTable,
    pub ics: InlineCacheTable,
    pub feedback: HashMap<u32, TypeFeedbackVector>,
    pub tier_up: TierUpController,
    pub regexp_cache: RegExpDfaCache,
    pub bytecode_cache: HashMap<SourceHash, BytecodeCacheBlob>,
    pub escape_results: HashMap<u32, ScalarReplacementResult>,
    escape_pass: ScalarReplacementPass,
    next_object_id: u64,
}

impl PritiJitSpecEngine {
    /// Creates a new `PritiJitSpecEngine` with default configuration.
    pub fn new() -> Self {
        Self::with_policy(TierUpPolicy::default())
    }

    /// Creates a new `PritiJitSpecEngine` using a custom `TierUpPolicy`.
    pub fn with_policy(policy: TierUpPolicy) -> Self {
        Self {
            shapes: ShapeTransitionTable::new(),
            ics: InlineCacheTable::new(),
            feedback: HashMap::new(),
            tier_up: TierUpController::with_policy(policy),
            regexp_cache: RegExpDfaCache::new(256),
            bytecode_cache: HashMap::new(),
            escape_results: HashMap::new(),
            escape_pass: ScalarReplacementPass::new(),
            next_object_id: 1,
        }
    }

    /// Allocates a new `JsObjectInstance` with `ShapeId::EMPTY` and populates `props`
    /// via deterministic Hidden-Class transitions.
    pub fn create_object(&mut self, props: &[(&str, JsVal)]) -> JsObjectInstance {
        let oid = ObjectId(self.next_object_id);
        self.next_object_id += 1;
        let mut obj = JsObjectInstance::new(oid, ShapeId::EMPTY, DEFAULT_IN_OBJECT_CAPACITY);
        for (k, v) in props {
            let rep = v.field_representation();
            let next_shape = self.shapes.add_property_transition_with_rep(
                obj.shape,
                k,
                PropertyAttributes::DATA_DEFAULT,
                rep,
            );
            obj.shape = next_shape;
            if let Some(node) = self.shapes.get_shape(next_shape).cloned() {
                if node.is_dictionary {
                    let sym = self.shapes.intern_key(k);
                    obj.dictionary_props.insert(sym, v.clone());
                } else if let Some(sym) = self.shapes.lookup_key(k) {
                    if let Some(desc) = node.lookup_own(sym) {
                        let is_in = node.is_in_object_slot(desc.slot_offset);
                        obj.write_slot(desc.slot_offset, is_in, v.clone());
                    }
                }
            }
        }
        obj
    }

    /// Executes a property load through `InlineCacheTable` (`E-01..E-03`).
    ///
    /// On an IC hit, reads directly from the cached slot offset in O(1).
    /// On an IC miss, resolves via `ShapeTransitionTable` and updates the IC state.
    pub fn ic_load_property(
        &mut self,
        site_id: u32,
        obj: &JsObjectInstance,
        key: &str,
        prototype_objects: &HashMap<ShapeId, JsObjectInstance>,
    ) -> Option<JsVal> {
        let sym = self.shapes.intern_key(key);

        // Dictionary-mode object bypasses fast-slot IC.
        if let Some(node) = self.shapes.get_shape(obj.shape) {
            if node.is_dictionary {
                return obj.dictionary_props.get(&sym).cloned();
            }
        }

        if let Some(entry) = self.ics.probe_load_ic(site_id, obj.shape, sym, &self.shapes) {
            if entry.is_own {
                return obj.read_slot(entry.slot_offset, entry.is_in_object).cloned();
            }
            if let Some(proto_obj) = prototype_objects.get(&entry.holder_shape) {
                return proto_obj
                    .read_slot(entry.slot_offset, entry.is_in_object)
                    .cloned();
            }
        }

        // Slow path: lookup through shape + prototype chain, then populate IC.
        let lookup = self.shapes.lookup_property_in_chain(obj.shape, key)?;
        let entry = PropertyIcEntry {
            receiver_shape: obj.shape,
            target_shape: None,
            holder_shape: lookup.holder_shape,
            slot_offset: lookup.slot_offset,
            is_in_object: lookup.is_in_object,
            is_own: lookup.is_own,
            is_accessor: lookup.attrs.is_accessor,
            field_rep: lookup.field_rep,
            validity_cell_id: lookup.validity_cell_id,
            validity_generation: lookup.validity_generation,
            hit_count: 1,
        };
        self.ics
            .update_load_ic(site_id, sym, entry, &mut self.shapes);

        if lookup.is_own {
            obj.read_slot(lookup.slot_offset, lookup.is_in_object).cloned()
        } else {
            prototype_objects
                .get(&lookup.holder_shape)
                .and_then(|po| po.read_slot(lookup.slot_offset, lookup.is_in_object))
                .cloned()
        }
    }

    /// Executes a property store through `InlineCacheTable`, performing shape transitions
    /// or field-representation widening when necessary (`E-01..E-03`).
    pub fn ic_store_property(
        &mut self,
        site_id: u32,
        obj: &mut JsObjectInstance,
        key: &str,
        val: JsVal,
    ) {
        let sym = self.shapes.intern_key(key);

        if let Some(node) = self.shapes.get_shape(obj.shape) {
            if node.is_dictionary {
                obj.dictionary_props.insert(sym, val);
                return;
            }
        }

        if let Some(entry) = self.ics.probe_store_ic(site_id, obj.shape, sym, &self.shapes) {
            if entry.field_rep.accepts(&val) {
                if let Some(target) = entry.target_shape {
                    obj.shape = target;
                }
                obj.write_slot(entry.slot_offset, entry.is_in_object, val);
                return;
            }
        }

        // Slow path: existing own property update vs adding a new property transition.
        let existing = self
            .shapes
            .get_shape(obj.shape)
            .and_then(|n| n.lookup_own(sym))
            .cloned();

        match existing {
            Some(desc) => {
                let mut active_shape = obj.shape;
                if !desc.field_rep.accepts(&val) {
                    active_shape = self.shapes.deprecate_and_widen_field_rep(
                        obj.shape,
                        key,
                        val.field_representation(),
                    );
                    obj.shape = active_shape;
                } else {
                    self.shapes.mark_property_mutable(active_shape, key);
                }
                let node = self.shapes.get_shape(active_shape).cloned();
                if let Some(n) = node {
                    let is_in = n.is_in_object_slot(desc.slot_offset);
                    let rep = n
                        .lookup_own(sym)
                        .map(|d| d.field_rep)
                        .unwrap_or(FieldRepresentation::Tagged);
                    obj.write_slot(desc.slot_offset, is_in, val);
                    let entry = PropertyIcEntry {
                        receiver_shape: active_shape,
                        target_shape: None,
                        holder_shape: active_shape,
                        slot_offset: desc.slot_offset,
                        is_in_object: is_in,
                        is_own: true,
                        is_accessor: desc.attrs.is_accessor,
                        field_rep: rep,
                        validity_cell_id: None,
                        validity_generation: 0,
                        hit_count: 1,
                    };
                    self.ics
                        .update_store_ic(site_id, sym, entry, &mut self.shapes);
                }
            }
            None => {
                let prev_shape = obj.shape;
                let next_shape = self.shapes.add_property_transition_with_rep(
                    prev_shape,
                    key,
                    PropertyAttributes::DATA_DEFAULT,
                    val.field_representation(),
                );
                let next_node = self.shapes.get_shape(next_shape).cloned();
                if let Some(n) = next_node {
                    if n.is_dictionary {
                        if let Some(prev_node) = self.shapes.get_shape(prev_shape).cloned() {
                            obj.migrate_to_dictionary(&prev_node);
                        }
                        obj.shape = next_shape;
                        obj.dictionary_props.insert(sym, val);
                    } else if let Some(desc) = n.lookup_own(sym) {
                        let is_in = n.is_in_object_slot(desc.slot_offset);
                        obj.shape = next_shape;
                        obj.write_slot(desc.slot_offset, is_in, val);
                        let entry = PropertyIcEntry {
                            receiver_shape: prev_shape,
                            target_shape: Some(next_shape),
                            holder_shape: next_shape,
                            slot_offset: desc.slot_offset,
                            is_in_object: is_in,
                            is_own: true,
                            is_accessor: false,
                            field_rep: desc.field_rep,
                            validity_cell_id: None,
                            validity_generation: 0,
                            hit_count: 1,
                        };
                        self.ics
                            .update_store_ic(site_id, sym, entry, &mut self.shapes);
                    }
                }
            }
        }
    }

    /// Deletes a property from `obj`, transitioning its shape to dictionary mode if needed.
    pub fn delete_property(&mut self, obj: &mut JsObjectInstance, key: &str) {
        let sym = self.shapes.intern_key(key);
        let prev_shape = obj.shape;
        let next_shape = self.shapes.delete_property_to_dictionary(prev_shape, key);
        let next_is_dict = self
            .shapes
            .get_shape(next_shape)
            .map(|n| n.is_dictionary)
            .unwrap_or(false);
        let prev_was_dict = self
            .shapes
            .get_shape(prev_shape)
            .map(|n| n.is_dictionary)
            .unwrap_or(false);

        if next_is_dict && !prev_was_dict {
            if let Some(prev_node) = self.shapes.get_shape(prev_shape).cloned() {
                obj.migrate_to_dictionary(&prev_node);
            }
        }
        obj.shape = next_shape;
        if next_is_dict {
            obj.dictionary_props.remove(&sym);
        }
    }

    /// Invalidates a prototype shape, clearing all dependent IC sites and megamorphic stubs.
    pub fn invalidate_prototype(&mut self, proto_shape: ShapeId) -> usize {
        let cell_id = self
            .shapes
            .get_shape(proto_shape)
            .and_then(|n| n.validity_cell_id);
        let affected_sites = self.shapes.invalidate_prototype_chain(proto_shape);
        self.ics.invalidate_sites(&affected_sites, cell_id)
    }

    /// Records a call IC observation (`E-04`).
    pub fn ic_record_call(
        &mut self,
        site_id: u32,
        bytecode_offset: u32,
        callee_fn_id: u32,
        receiver_shape: ShapeId,
        arg_count: u8,
    ) -> &CallIcSite {
        self.ics
            .record_call(site_id, bytecode_offset, callee_fn_id, receiver_shape, arg_count)
    }

    /// Records an element-kind IC observation (`E-05`).
    pub fn ic_record_element(
        &mut self,
        site_id: u32,
        bytecode_offset: u32,
        kind: ElementKind,
        index: i64,
        is_oob: bool,
        is_hole: bool,
    ) -> &ElementKindIc {
        self.ics
            .record_element_access(site_id, bytecode_offset, kind, index, is_oob, is_hole)
    }

    /// Runs Escape Analysis & Scalar Replacement on `func` and stores the result (`E-06`).
    pub fn run_escape_analysis(&mut self, func: &IrFunction) -> &ScalarReplacementResult {
        let res = self.escape_pass.run(func);
        self.escape_results.insert(func.fn_id, res);
        self.escape_results
            .get(&func.fn_id)
            .expect("inserted above")
    }

    /// Materializes scalarized objects at `bytecode_offset` during a deoptimization of `fn_id`.
    pub fn materialize_deopt_objects(
        &mut self,
        fn_id: u32,
        bytecode_offset: u32,
        vreg_values: &HashMap<VirtualReg, JsVal>,
    ) -> HashMap<u32, JsObjectInstance> {
        let descs = match self
            .escape_results
            .get(&fn_id)
            .and_then(|r| r.deopt_descriptors.get(&bytecode_offset))
        {
            Some(d) => d.clone(),
            None => return HashMap::new(),
        };
        DeoptMaterializer::materialize_objects(
            &descs,
            vreg_values,
            &self.shapes,
            &mut self.next_object_id,
        )
    }

    /// Compiles or retrieves a cached RegExp DFA (`E-07`).
    pub fn compile_regexp(
        &mut self,
        pattern: &str,
        flags: RegExpFlags,
    ) -> Result<&CompiledDfa, RegexCompileError> {
        self.regexp_cache.get_or_compile(pattern, flags)
    }

    /// Serializes and stores compiled bytecode chunks in the in-memory cache (`E-08`).
    pub fn cache_bytecode(
        &mut self,
        source: &[u8],
        chunks: &[CachedFunctionChunk],
    ) -> Result<SourceHash, BytecodeCodecError> {
        let hash = SourceHash::compute(source);
        let blob = BytecodeSerializer::serialize(hash, chunks)?;
        self.bytecode_cache.insert(hash, blob);
        Ok(hash)
    }

    /// Loads and integrity-validates cached bytecode chunks for `source` (`E-08`).
    pub fn load_cached_bytecode(
        &self,
        source: &[u8],
    ) -> Result<Vec<CachedFunctionChunk>, BytecodeCodecError> {
        let hash = SourceHash::compute(source);
        let blob = self
            .bytecode_cache
            .get(&hash)
            .ok_or(BytecodeCodecError::SourceHashMismatch)?;
        let (_hdr, chunks) = BytecodeDeserializer::deserialize(&blob.bytes, Some(hash))?;
        Ok(chunks)
    }

    /// Returns or initializes the `TypeFeedbackVector` for `fn_id` (`E-09`).
    pub fn feedback_mut(&mut self, fn_id: u32) -> &mut TypeFeedbackVector {
        self.feedback
            .entry(fn_id)
            .or_insert_with(|| TypeFeedbackVector::new(fn_id))
    }

    /// Records a function invocation and evaluates Tier-0 -> Tier-1 -> Tier-2 tier-up (`E-10`).
    pub fn tick_function_entry(&mut self, fn_id: u32) -> TierUpDecision {
        let fb = self
            .feedback
            .entry(fn_id)
            .or_insert_with(|| TypeFeedbackVector::new(fn_id));
        fb.record_invocation();
        self.tier_up.evaluate_function_entry(fn_id, fb)
    }

    /// Records a loop backedge and evaluates OSR loop tier-up (`E-10`).
    pub fn tick_loop_backedge(
        &mut self,
        fn_id: u32,
        loop_header_offset: u32,
        live_local_types: &[(u16, ObservedTypes)],
        stack_depth: u16,
    ) -> TierUpDecision {
        let fb = self
            .feedback
            .entry(fn_id)
            .or_insert_with(|| TypeFeedbackVector::new(fn_id));
        fb.record_backedge(loop_header_offset);
        self.tier_up.evaluate_loop_backedge(
            fn_id,
            loop_header_offset,
            fb,
            live_local_types,
            stack_depth,
        )
    }

    /// Triggers a speculative deoptimization event for `fn_id` (`E-11`, `E-12`).
    pub fn trigger_deopt(
        &mut self,
        fn_id: u32,
        bytecode_offset: u32,
        reason: DeoptReason,
        materialized_objects: u32,
    ) -> ExecutionTier {
        let current_invocations = self
            .feedback
            .get(&fn_id)
            .map(|f| f.invocation_count)
            .unwrap_or(0);
        self.tier_up.record_deopt(
            fn_id,
            bytecode_offset,
            reason,
            current_invocations,
            materialized_objects,
        )
    }

    /// Returns a unified diagnostics snapshot across all subsystems.
    pub fn diagnostics(&self) -> EngineDiagnostics {
        let total_scalarized_allocations = self
            .escape_results
            .values()
            .map(|r| r.stats.scalarized_allocations)
            .sum();
        EngineDiagnostics {
            shape_stats: self.shapes.stats().clone(),
            ic_stats: self.ics.stats().clone(),
            tier_up_stats: self.tier_up.stats().clone(),
            regexp_cache_size: self.regexp_cache.len(),
            regexp_cache_hits: self.regexp_cache.cache_hits,
            regexp_cache_misses: self.regexp_cache.cache_misses,
            regexp_fallbacks: self.regexp_cache.compile_fallbacks,
            bytecode_cache_entries: self.bytecode_cache.len(),
            analyzed_escape_functions: self.escape_results.len(),
            total_scalarized_allocations,
        }
    }
}

impl Default for PritiJitSpecEngine {
    fn default() -> Self {
        Self::new()
    }
}
