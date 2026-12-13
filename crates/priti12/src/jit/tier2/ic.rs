//! Tier-2 Inline-Cache Type/Shape Feedback Vector & Speculative Heap Snapshot Runtime.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Tracks per-bytecode-site runtime feedback (monomorphic -> polymorphic -> megamorphic)
//! for property accesses, element accesses, and call targets, and provides safe unboxing
//! bridges for dense numeric JS `Array`s and monomorphic numeric object slots so hot loops
//! can run entirely on flat unboxed `f64` arrays without touching `Val` enums per iteration.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::bytecode::FunctionCode;
use crate::heap::{Heap, ObjRef, ObjectKind, ShapeId, Slot};
use crate::value::Val;

/// Maximum polymorphic entries tracked per site before transitioning to megamorphic.
pub const MAX_POLY_SHAPES: usize = 4;

/// Lattice state of an inline-cache feedback slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IcState {
    Uninitialized,
    Monomorphic,
    Polymorphic,
    Megamorphic,
}

/// Observed value representation tag for speculative unboxing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ValueTag {
    None,
    Int32,
    Number,
    Bool,
    String,
    Object,
    Any,
}

impl ValueTag {
    #[allow(dead_code)]
    pub(crate) fn from_val(v: &Val) -> Self {
        match v {
            Val::Number(n) => {
                if n.is_finite() && n.fract() == 0.0 && *n >= i32::MIN as f64 && *n <= i32::MAX as f64 && !(*n == 0.0 && n.is_sign_negative()) {
                    Self::Int32
                } else {
                    Self::Number
                }
            }
            Val::Bool(_) => Self::Bool,
            Val::String(_) => Self::String,
            Val::Object(_) => Self::Object,
            _ => Self::Any,
        }
    }

    pub fn join(self, other: Self) -> Self {
        if self == Self::None {
            return other;
        }
        if other == Self::None || self == other {
            return self;
        }
        match (self, other) {
            (Self::Int32, Self::Number) | (Self::Number, Self::Int32) => Self::Number,
            _ => Self::Any,
        }
    }

    #[inline]
    pub fn is_number(self) -> bool {
        matches!(self, Self::Int32 | Self::Number)
    }
}

/// One shape-to-slot mapping recorded by a property inline cache.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PropIcEntry {
    pub shape: ShapeId,
    pub slot_index: u16,
    pub is_own_data: bool,
    pub value_tag: ValueTag,
}

/// Per-site property access feedback (`GetProp` / `SetProp` / `LoadLocalGetProp`).
#[derive(Clone, Debug)]
pub struct PropFeedback {
    pub state: IcState,
    pub entries: Vec<PropIcEntry>,
    pub hit_count: u32,
}

impl Default for PropFeedback {
    fn default() -> Self {
        Self { state: IcState::Uninitialized, entries: Vec::new(), hit_count: 0 }
    }
}

impl PropFeedback {
    #[allow(dead_code)]
    pub(crate) fn record(&mut self, shape: ShapeId, slot_index: u16, is_own_data: bool, val: &Val) {
        self.hit_count = self.hit_count.saturating_add(1);
        let tag = ValueTag::from_val(val);
        if self.state == IcState::Megamorphic {
            return;
        }
        for e in &mut self.entries {
            if e.shape == shape {
                e.slot_index = slot_index;
                e.is_own_data &= is_own_data;
                e.value_tag = e.value_tag.join(tag);
                return;
            }
        }
        if self.entries.len() < MAX_POLY_SHAPES {
            self.entries.push(PropIcEntry { shape, slot_index, is_own_data, value_tag: tag });
            self.state = if self.entries.len() == 1 {
                IcState::Monomorphic
            } else {
                IcState::Polymorphic
            };
        } else {
            self.entries.clear();
            self.state = IcState::Megamorphic;
        }
    }

    /// Returns `(shape, slot_index)` iff this site is strictly monomorphic own numeric data.
    pub fn monomorphic_numeric(&self) -> Option<(ShapeId, u16)> {
        if self.state == IcState::Monomorphic
            && let Some(e) = self.entries.first()
            && e.is_own_data
            && e.value_tag.is_number()
        {
            Some((e.shape, e.slot_index))
        } else {
            None
        }
    }
}

/// Kind of indexed receiver observed at a `GetElem` / `SetElem` site.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ElemReceiverKind {
    None,
    DenseNumArray,
    DenseArray,
    TypedArray,
    String,
    Generic,
}

impl ElemReceiverKind {
    pub fn join(self, other: Self) -> Self {
        if self == Self::None {
            return other;
        }
        if other == Self::None || self == other {
            return self;
        }
        match (self, other) {
            (Self::DenseNumArray, Self::DenseArray) | (Self::DenseArray, Self::DenseNumArray) => {
                Self::DenseArray
            }
            _ => Self::Generic,
        }
    }
}

/// Per-site indexed access feedback (`GetElem` / `SetElem`).
#[derive(Clone, Debug)]
pub struct ElemFeedback {
    pub receiver: ElemReceiverKind,
    pub elem_tag: ValueTag,
    pub saw_oob: bool,
    pub saw_hole: bool,
    pub hit_count: u32,
}

impl Default for ElemFeedback {
    fn default() -> Self {
        Self {
            receiver: ElemReceiverKind::None,
            elem_tag: ValueTag::None,
            saw_oob: false,
            saw_hole: false,
            hit_count: 0,
        }
    }
}

impl ElemFeedback {
    #[allow(dead_code)]
    pub(crate) fn record(&mut self, kind: ElemReceiverKind, elem_val: Option<&Val>, oob: bool) {
        self.hit_count = self.hit_count.saturating_add(1);
        self.receiver = self.receiver.join(kind);
        self.saw_oob |= oob;
        match elem_val {
            Some(Val::Empty) => self.saw_hole = true,
            Some(v) => self.elem_tag = self.elem_tag.join(ValueTag::from_val(v)),
            None => {}
        }
    }

    pub fn is_dense_numeric_in_bounds(&self) -> bool {
        self.receiver == ElemReceiverKind::DenseNumArray
            && self.elem_tag.is_number()
            && !self.saw_oob
            && !self.saw_hole
    }
}

/// Per-site call target feedback (`Call`).
#[derive(Clone, Debug, Default)]
pub struct CallFeedback {
    pub state: IcState,
    pub target: Option<Rc<FunctionCode>>,
    pub call_count: u32,
    pub arg_tags: Vec<ValueTag>,
}

impl Default for IcState {
    fn default() -> Self {
        Self::Uninitialized
    }
}

impl CallFeedback {
    #[allow(dead_code)]
    pub(crate) fn record(&mut self, callee: &Rc<FunctionCode>, args: &[Val]) {
        self.call_count = self.call_count.saturating_add(1);
        if self.arg_tags.len() < args.len() {
            self.arg_tags.resize(args.len(), ValueTag::None);
        }
        for (slot, a) in self.arg_tags.iter_mut().zip(args) {
            *slot = slot.join(ValueTag::from_val(a));
        }
        match self.state {
            IcState::Uninitialized => {
                self.target = Some(callee.clone());
                self.state = IcState::Monomorphic;
            }
            IcState::Monomorphic => {
                if let Some(ref prev) = self.target
                    && !Rc::ptr_eq(prev, callee)
                {
                    self.target = None;
                    self.state = IcState::Polymorphic;
                }
            }
            IcState::Polymorphic | IcState::Megamorphic => {
                self.state = IcState::Megamorphic;
            }
        }
    }

    pub fn monomorphic_target(&self) -> Option<&Rc<FunctionCode>> {
        if self.state == IcState::Monomorphic { self.target.as_ref() } else { None }
    }
}

/// Function-wide runtime type/shape feedback table indexed by bytecode IP.
#[derive(Clone, Debug, Default)]
pub struct FeedbackVector {
    pub invocations: u32,
    pub loop_ticks: u32,
    pub props: HashMap<u32, PropFeedback>,
    pub elems: HashMap<u32, ElemFeedback>,
    pub calls: HashMap<u32, CallFeedback>,
}

impl FeedbackVector {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub(crate) fn record_prop(&mut self, ip: u32, shape: ShapeId, slot_index: u16, is_own_data: bool, val: &Val) {
        self.props.entry(ip).or_default().record(shape, slot_index, is_own_data, val);
    }

    #[allow(dead_code)]
    pub(crate) fn record_elem(&mut self, ip: u32, kind: ElemReceiverKind, elem_val: Option<&Val>, oob: bool) {
        self.elems.entry(ip).or_default().record(kind, elem_val, oob);
    }

    #[allow(dead_code)]
    pub(crate) fn record_call(&mut self, ip: u32, callee: &Rc<FunctionCode>, args: &[Val]) {
        self.calls.entry(ip).or_default().record(callee, args);
    }

    /// True when the function has crossed the Tier-2 promotion hotness threshold.
    pub fn is_hot_for_tier2(&self) -> bool {
        self.invocations >= 32 || self.loop_ticks >= 256
    }
}

/// Shared per-function feedback cell (safe interior mutability for interpreter profiling).
#[derive(Default, Clone)]
pub struct FeedbackCell(pub Rc<RefCell<FeedbackVector>>);

// ---------------------------------------------------------------------------
// Safe Unboxing Snapshots for Dense Numeric Arrays & Monomorphic Objects

/// Maximum unboxed elements copied into a flat `f64` scratch view for dense-array OSR.
pub const MAX_UNBOXED_ARRAY_ELEMS: usize = 65_536;

/// Unboxed dense numeric JS `Array` buffer synchronized at OSR entry & exit/deopt.
#[derive(Debug)]
pub struct UnboxedDenseArray {
    pub obj: ObjRef,
    pub data: Vec<f64>,
    pub dirty: bool,
}

impl UnboxedDenseArray {
    /// Attempts to snapshot a plain JS `Array` whose elements are all dense `Val::Number`s.
    pub fn try_snapshot(heap: &Heap, obj: ObjRef, dirty: bool) -> Option<Self> {
        let ObjectKind::Array(elements) = &heap.get(obj).kind else {
            return None;
        };
        if elements.len() > MAX_UNBOXED_ARRAY_ELEMS {
            return None;
        }
        let mut data = Vec::with_capacity(elements.len());
        for v in elements {
            match *v {
                Val::Number(n) => data.push(n),
                _ => return None,
            }
        }
        Some(Self { obj, data, dirty })
    }

    /// Writes modified unboxed `f64` elements back into the JS `Array` on OSR exit/deopt.
    pub fn commit(&self, heap: &mut Heap) {
        if !self.dirty {
            return;
        }
        if let ObjectKind::Array(elements) = &mut heap.get_mut(self.obj).kind
            && elements.len() == self.data.len()
        {
            for (dst, &src) in elements.iter_mut().zip(&self.data) {
                *dst = Val::Number(src);
            }
        }
    }
}

/// Unboxed numeric own-property vector for a monomorphic JS object (`ShapeId`-guarded).
#[derive(Debug)]
pub struct UnboxedObjSlots {
    pub obj: ObjRef,
    pub shape: ShapeId,
    /// `(slot_index, unboxed_f64)` pairs for numeric data slots accessed by the hot loop.
    pub slot_indices: Vec<u16>,
    pub values: Vec<f64>,
    pub dirty: bool,
}

impl UnboxedObjSlots {
    /// Validates `obj`'s `ShapeId` and snapshots all requested own numeric data slots.
    pub fn try_snapshot(
        heap: &Heap,
        obj: ObjRef,
        expected_shape: ShapeId,
        slot_indices: &[u16],
        dirty: bool,
    ) -> Option<Self> {
        let o = heap.get(obj);
        if o.shape != expected_shape {
            return None;
        }
        let mut values = Vec::with_capacity(slot_indices.len());
        for &idx in slot_indices {
            match o.slots.get(idx as usize) {
                Some(Slot::Data(Val::Number(n))) => values.push(*n),
                _ => return None,
            }
        }
        Some(Self {
            obj,
            shape: expected_shape,
            slot_indices: slot_indices.to_vec(),
            values,
            dirty,
        })
    }

    /// Commits dirty unboxed numeric property values back into `obj.slots`.
    pub fn commit(&self, heap: &mut Heap) {
        if !self.dirty {
            return;
        }
        let o = heap.get_mut(self.obj);
        if o.shape != self.shape {
            return;
        }
        for (&idx, &val) in self.slot_indices.iter().zip(&self.values) {
            if let Some(Slot::Data(slot_val)) = o.slots.get_mut(idx as usize) {
                *slot_val = Val::Number(val);
            }
        }
    }
}
