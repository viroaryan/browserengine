#![forbid(unsafe_code)]
//! `priti12` Production Runtime Polish (Phase 7/10 Part A).
//!
//! Five production-grade runtime subsystems for the `priti12` JavaScript engine:
//! 1. **Spec-Exact `WeakRef` / `FinalizationRegistry` & Tri-Color GC Barriers**:
//!    `KeepDuringJobSet`, `WeakRefTable`, `FinalizationRegistryTable`,
//!    `TriColorGcBarrier`, `EphemeronSolver`, and `WeakGcCoordinator`.
//! 2. **Superinstruction Bytecode Fuser & Dispatch Engine**:
//!    `SuperOp`, `SuperinstructionFuser`, `FusedChunk`, `SuperVmExecutor`, and
//!    `EquivalenceVerifier` with jump-target relocation and unfused-vs-fused checking.
//! 3. **ECMA-426 SourceMap v3 VLQ Codec & StackTrace Symbolicator**:
//!    `Base64Vlq`, `SourceMapV3`, `MappingSegment`, `OriginalLocation`,
//!    `SourceMapBuilder`, and `StackFrameSymbolicator`.
//! 4. **Binary Structured Clone Wire Codec**:
//!    `StructuredWireEncoder`, `StructuredWireDecoder`, `WireValue`, `WireGraph`,
//!    `WireCodecLimits`, and `WireError` with cyclic object-ID reference tables.
//! 5. **ES Module Graph Linker & Top-Level `await` Evaluator**:
//!    `ModuleGraphLinker`, `ModuleRecord`, `ModuleStatus`, `ExportBinding`,
//!    and `ModuleEvalResult` with Tarjan SCC linking and async DFS evaluation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::{self, Write as FmtWrite};

// ============================================================================
// SECTION 1: Spec-Exact WeakRef / FinalizationRegistry & Tri-Color GC Barriers
// ============================================================================

/// Strongly-typed heap object identifier tracked by the weak-reference and GC
/// barrier subsystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GcObjId(pub u64);

impl fmt::Display for GcObjId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Obj#{}", self.0)
    }
}

/// Unique identifier for a `WeakRef` cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WeakRefId(pub u64);

/// Unique identifier for a `FinalizationRegistry` instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegistryId(pub u64);

/// Unique identifier for a `WeakMap` ephemeron table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WeakMapId(pub u64);

/// Unique identifier for a registered cleanup callback function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallbackId(pub u64);

/// Monotonic ECMAScript job-turn epoch counter incremented on every
/// `ClearKeptObjects` boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobEpoch(pub u64);

/// Classification of a value for ECMA-262 `CanBeHeldWeakly(v)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WeakTargetKind {
    /// Ordinary or exotic ECMAScript Object.
    Object,
    /// Non-registered Symbol (`Symbol("desc")`), permitted since ES2023.
    NonRegisteredSymbol,
    /// Registered Symbol (`Symbol.for("key")`), forbidden as weak target.
    RegisteredSymbol,
    /// Primitive value (Number, String, Boolean, BigInt, Undefined, Null).
    Primitive,
}

impl WeakTargetKind {
    /// Returns `true` iff ECMA-262 `CanBeHeldWeakly` accepts this kind.
    #[inline]
    pub const fn can_be_held_weakly(self) -> bool {
        matches!(self, Self::Object | Self::NonRegisteredSymbol)
    }
}

/// Value stored as `heldValue` in a `FinalizationRegistry` registration cell.
#[derive(Debug, Clone, PartialEq)]
pub enum HeldValue {
    /// `undefined`
    Undefined,
    /// `null`
    Null,
    /// Boolean primitive.
    Bool(bool),
    /// Numeric primitive (IEEE 754 `f64`).
    Number(f64),
    /// String primitive.
    Str(String),
    /// Reference to a GC-managed object or non-registered symbol.
    Object(GcObjId),
}

impl HeldValue {
    /// Extracts the underlying `GcObjId` if this held value references a heap object.
    #[inline]
    pub const fn as_obj_id(&self) -> Option<GcObjId> {
        match self {
            Self::Object(id) => Some(*id),
            _ => None,
        }
    }
}

/// Errors raised by `WeakRef`, `FinalizationRegistry`, or GC barrier operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeakGcError {
    /// Target failed `CanBeHeldWeakly(target)`.
    InvalidWeakTarget(WeakTargetKind),
    /// Unregister token failed `CanBeHeldWeakly(token)`.
    InvalidUnregisterToken(WeakTargetKind),
    /// `SameValue(target, heldValue)` is `true` in `FinalizationRegistry.prototype.register`.
    TargetAndHeldValueIdentical(GcObjId),
    /// Unknown `WeakRefId`.
    UnknownWeakRef(WeakRefId),
    /// Unknown `RegistryId`.
    UnknownRegistry(RegistryId),
    /// Unknown `GcObjId` in heap graph.
    UnknownObject(GcObjId),
    /// Tri-color GC invariant violation detected during verification.
    TriColorViolation {
        /// Source object that was already shaded black.
        black_holder: GcObjId,
        /// Target object that remained white.
        white_target: GcObjId,
        /// Barrier mode active when the violation was detected.
        mode: BarrierMode,
    },
    /// Attempted to mutate or step marking outside an active marking cycle.
    MarkingNotActive,
    /// Attempted to begin marking while a previous cycle is still active.
    MarkingAlreadyActive,
    /// Re-entrant `cleanupSome` invocation on the same registry.
    ReentrantCleanupSome(RegistryId),
}

impl fmt::Display for WeakGcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWeakTarget(k) => {
                write!(f, "TypeError: value of kind {:?} cannot be held weakly", k)
            }
            Self::InvalidUnregisterToken(k) => {
                write!(
                    f,
                    "TypeError: unregister token of kind {:?} cannot be held weakly",
                    k
                )
            }
            Self::TargetAndHeldValueIdentical(id) => {
                write!(
                    f,
                    "TypeError: target and heldValue must not be the same object ({})",
                    id
                )
            }
            Self::UnknownWeakRef(id) => write!(f, "Unknown WeakRefId({})", id.0),
            Self::UnknownRegistry(id) => write!(f, "Unknown RegistryId({})", id.0),
            Self::UnknownObject(id) => write!(f, "Unknown GcObjId({})", id.0),
            Self::TriColorViolation {
                black_holder,
                white_target,
                mode,
            } => write!(
                f,
                "Tri-color invariant violation ({:?}): black {} points to white {}",
                mode, black_holder, white_target
            ),
            Self::MarkingNotActive => write!(f, "GC marking cycle is not active"),
            Self::MarkingAlreadyActive => write!(f, "GC marking cycle is already active"),
            Self::ReentrantCleanupSome(id) => {
                write!(f, "Re-entrant cleanupSome on RegistryId({})", id.0)
            }
        }
    }
}

impl std::error::Error for WeakGcError {}

/// Audit record of an object pinned into `KeepDuringJobSet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeptEntryRecord {
    /// Object pinned during the current job turn.
    pub target: GcObjId,
    /// Epoch in which it was pinned.
    pub epoch: JobEpoch,
    /// Number of times `AddToKeptObjects` was called for this target in this turn.
    pub pin_count: u32,
}

/// Spec-exact ECMA-262 §9.9 `[[KeptAlive]]` set.
///
/// Guarantees that any target returned by `WeakRef.prototype.deref()` or passed
/// to `new WeakRef(target)` remains strongly reachable until the host invokes
/// `clear_kept_objects()` at a job-turn checkpoint.
#[derive(Debug, Clone)]
pub struct KeepDuringJobSet {
    epoch: JobEpoch,
    kept: BTreeMap<GcObjId, u32>,
    total_pins_lifetime: u64,
    total_clears: u64,
    peak_kept_size: usize,
}

impl Default for KeepDuringJobSet {
    fn default() -> Self {
        Self::new()
    }
}

impl KeepDuringJobSet {
    /// Creates an empty `KeepDuringJobSet` starting at epoch `0`.
    pub fn new() -> Self {
        Self {
            epoch: JobEpoch(0),
            kept: BTreeMap::new(),
            total_pins_lifetime: 0,
            total_clears: 0,
            peak_kept_size: 0,
        }
    }

    /// ECMA-262 `AddToKeptObjects(value)`.
    ///
    /// Pins `target` strongly for the remainder of the current job turn.
    pub fn add_to_kept_objects(&mut self, target: GcObjId) {
        let count = self.kept.entry(target).or_insert(0);
        *count = count.saturating_add(1);
        self.total_pins_lifetime = self.total_pins_lifetime.saturating_add(1);
        if self.kept.len() > self.peak_kept_size {
            self.peak_kept_size = self.kept.len();
        }
    }

    /// ECMA-262 `ClearKeptObjects()`.
    ///
    /// Releases all kept objects at the end of a job turn and advances the
    /// `JobEpoch`. Returns the number of distinct objects released.
    pub fn clear_kept_objects(&mut self) -> usize {
        let released = self.kept.len();
        self.kept.clear();
        self.epoch = JobEpoch(self.epoch.0.saturating_add(1));
        self.total_clears = self.total_clears.saturating_add(1);
        released
    }

    /// Returns `true` if `target` is currently pinned in the active job turn.
    #[inline]
    pub fn contains(&self, target: GcObjId) -> bool {
        self.kept.contains_key(&target)
    }

    /// Returns the number of distinct objects currently pinned.
    #[inline]
    pub fn len(&self) -> usize {
        self.kept.len()
    }

    /// Returns `true` if no objects are currently pinned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    /// Returns the current job epoch.
    #[inline]
    pub const fn current_epoch(&self) -> JobEpoch {
        self.epoch
    }

    /// Exports all currently pinned objects as GC roots.
    pub fn export_roots(&self) -> Vec<GcObjId> {
        self.kept.keys().copied().collect()
    }

    /// Returns an audit snapshot of currently kept entries.
    pub fn snapshot(&self) -> Vec<KeptEntryRecord> {
        self.kept
            .iter()
            .map(|(&target, &pin_count)| KeptEntryRecord {
                target,
                epoch: self.epoch,
                pin_count,
            })
            .collect()
    }

    /// Lifetime count of `add_to_kept_objects` calls.
    #[inline]
    pub const fn total_pins_lifetime(&self) -> u64 {
        self.total_pins_lifetime
    }

    /// Number of job boundaries cleared.
    #[inline]
    pub const fn total_clears(&self) -> u64 {
        self.total_clears
    }

    /// High-water mark of simultaneously kept objects.
    #[inline]
    pub const fn peak_kept_size(&self) -> usize {
        self.peak_kept_size
    }
}

/// Internal entry for a `WeakRef` cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeakRefEntry {
    /// Identifier of this `WeakRef`.
    pub id: WeakRefId,
    /// Target object, or `None` once reclaimed by GC.
    pub target: Option<GcObjId>,
    /// Kind of target validated at construction time.
    pub target_kind: WeakTargetKind,
    /// Epoch in which the `WeakRef` was constructed.
    pub created_epoch: JobEpoch,
    /// Epoch in which the target was cleared (if cleared).
    pub cleared_epoch: Option<JobEpoch>,
}

/// Aggregate statistics for `WeakRefTable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WeakRefStats {
    /// Total `WeakRef` instances ever created.
    pub total_created: u64,
    /// Currently live (non-cleared) `WeakRef` entries.
    pub live_count: usize,
    /// Currently cleared `WeakRef` entries.
    pub cleared_count: usize,
    /// Total successful `deref()` calls.
    pub successful_derefs: u64,
    /// Total `deref()` calls returning `None`.
    pub empty_derefs: u64,
}

/// Spec-exact table managing all `WeakRef` instances in a realm/isolate.
#[derive(Debug, Clone)]
pub struct WeakRefTable {
    next_id: u64,
    entries: BTreeMap<WeakRefId, WeakRefEntry>,
    successful_derefs: u64,
    empty_derefs: u64,
}

impl Default for WeakRefTable {
    fn default() -> Self {
        Self::new()
    }
}

impl WeakRefTable {
    /// Creates an empty `WeakRefTable`.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: BTreeMap::new(),
            successful_derefs: 0,
            empty_derefs: 0,
        }
    }

    /// Creates a new `WeakRef` targeting `target` (ECMA-262 §26.1.1.1).
    ///
    /// Per specification, `new WeakRef(target)` validates `CanBeHeldWeakly(target)`
    /// and immediately calls `AddToKeptObjects(target)` so the target cannot be
    /// collected during the job turn in which the `WeakRef` was created.
    pub fn create(
        &mut self,
        target: GcObjId,
        kind: WeakTargetKind,
        kept_set: &mut KeepDuringJobSet,
    ) -> Result<WeakRefId, WeakGcError> {
        if !kind.can_be_held_weakly() {
            return Err(WeakGcError::InvalidWeakTarget(kind));
        }
        let id = WeakRefId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        kept_set.add_to_kept_objects(target);
        self.entries.insert(
            id,
            WeakRefEntry {
                id,
                target: Some(target),
                target_kind: kind,
                created_epoch: kept_set.current_epoch(),
                cleared_epoch: None,
            },
        );
        Ok(id)
    }

    /// Performs `WeakRef.prototype.deref()` (ECMA-262 §26.1.3.2 / `WeakRefDeref`).
    ///
    /// If the target is still present, adds it to `kept_set` via
    /// `AddToKeptObjects` and returns `Ok(Some(target))`. Otherwise returns
    /// `Ok(None)`.
    pub fn deref(
        &mut self,
        id: WeakRefId,
        kept_set: &mut KeepDuringJobSet,
    ) -> Result<Option<GcObjId>, WeakGcError> {
        let entry = self
            .entries
            .get(&id)
            .ok_or(WeakGcError::UnknownWeakRef(id))?;
        match entry.target {
            Some(target) => {
                kept_set.add_to_kept_objects(target);
                self.successful_derefs = self.successful_derefs.saturating_add(1);
                Ok(Some(target))
            }
            None => {
                self.empty_derefs = self.empty_derefs.saturating_add(1);
                Ok(None)
            }
        }
    }

    /// Inspects a `WeakRefEntry` without triggering `AddToKeptObjects`.
    pub fn get(&self, id: WeakRefId) -> Option<&WeakRefEntry> {
        self.entries.get(&id)
    }

    /// Atomic GC sweep hook: clears all `WeakRef` cells whose targets are NOT
    /// in `live_objects` and NOT pinned in `kept_set`.
    ///
    /// Returns the list of `WeakRefId`s cleared during this sweep.
    pub fn sweep_dead_targets(
        &mut self,
        live_objects: &HashSet<GcObjId>,
        kept_set: &KeepDuringJobSet,
    ) -> Vec<WeakRefId> {
        let epoch = kept_set.current_epoch();
        let mut cleared = Vec::new();
        for entry in self.entries.values_mut() {
            if let Some(target) = entry.target
                && !live_objects.contains(&target)
                && !kept_set.contains(target)
            {
                entry.target = None;
                entry.cleared_epoch = Some(epoch);
                cleared.push(entry.id);
            }
        }
        cleared
    }

    /// Removes a `WeakRef` record itself when the `WeakRef` wrapper object is
    /// garbage-collected.
    pub fn remove_weak_ref(&mut self, id: WeakRefId) -> Option<WeakRefEntry> {
        self.entries.remove(&id)
    }

    /// Returns aggregate statistics for this table.
    pub fn stats(&self) -> WeakRefStats {
        let mut live_count = 0usize;
        let mut cleared_count = 0usize;
        for entry in self.entries.values() {
            if entry.target.is_some() {
                live_count += 1;
            } else {
                cleared_count += 1;
            }
        }
        WeakRefStats {
            total_created: self.next_id.saturating_sub(1),
            live_count,
            cleared_count,
            successful_derefs: self.successful_derefs,
            empty_derefs: self.empty_derefs,
        }
    }
}

/// Registration cell inside a `FinalizationRegistry`.
#[derive(Debug, Clone, PartialEq)]
pub struct FinalizationCell {
    /// Monotonic cell sequence number within the registry.
    pub cell_seq: u64,
    /// Weakly held target object, or `None` once the target is reclaimed.
    pub weak_target: Option<GcObjId>,
    /// Value passed to the cleanup callback when the target is collected.
    pub held_value: HeldValue,
    /// Optional token used to cancel this registration via `unregister(token)`.
    pub unregister_token: Option<GcObjId>,
    /// Epoch in which the cell was registered.
    pub registered_epoch: JobEpoch,
}

/// A queued finalizer callback invocation awaiting host execution.
#[derive(Debug, Clone, PartialEq)]
pub struct FinalizationJob {
    /// Registry that produced this job.
    pub registry_id: RegistryId,
    /// Cleanup callback identifier.
    pub cleanup_callback: CallbackId,
    /// Held value to pass to the cleanup callback.
    pub held_value: HeldValue,
    /// Job epoch when the target was observed dead.
    pub enqueued_epoch: JobEpoch,
}

/// Internal state of a single `FinalizationRegistry`.
#[derive(Debug, Clone)]
pub struct FinalizationRegistryRecord {
    /// Unique identifier of this registry.
    pub id: RegistryId,
    /// Cleanup callback invoked for each finalized cell.
    pub cleanup_callback: CallbackId,
    /// Diagnostic label for debugging/telemetry.
    pub label: String,
    /// Active registration cells (`weak_target` is `Some` until GC clears it).
    pub cells: Vec<FinalizationCell>,
    /// Re-entrancy guard for `cleanupSome`.
    pub in_cleanup_some: bool,
    /// Total cells registered over the registry's lifetime.
    pub total_registered: u64,
    /// Total cells unregistered via `unregister(token)`.
    pub total_unregistered: u64,
    /// Total cells finalized and queued for cleanup.
    pub total_finalized: u64,
}

/// Spec-exact ECMA-262 §26.2 `FinalizationRegistry` table and callback queue.
#[derive(Debug, Clone)]
pub struct FinalizationRegistryTable {
    next_registry_id: u64,
    next_cell_seq: u64,
    registries: BTreeMap<RegistryId, FinalizationRegistryRecord>,
    pending_jobs: VecDeque<FinalizationJob>,
}

impl Default for FinalizationRegistryTable {
    fn default() -> Self {
        Self::new()
    }
}

impl FinalizationRegistryTable {
    /// Creates an empty `FinalizationRegistryTable`.
    pub fn new() -> Self {
        Self {
            next_registry_id: 1,
            next_cell_seq: 1,
            registries: BTreeMap::new(),
            pending_jobs: VecDeque::new(),
        }
    }

    /// Creates a new `FinalizationRegistry` with the specified cleanup callback.
    pub fn create_registry(&mut self, cleanup_callback: CallbackId, label: impl Into<String>) -> RegistryId {
        let id = RegistryId(self.next_registry_id);
        self.next_registry_id = self.next_registry_id.saturating_add(1);
        self.registries.insert(
            id,
            FinalizationRegistryRecord {
                id,
                cleanup_callback,
                label: label.into(),
                cells: Vec::new(),
                in_cleanup_some: false,
                total_registered: 0,
                total_unregistered: 0,
                total_finalized: 0,
            },
        );
        id
    }

    /// Implements `FinalizationRegistry.prototype.register(target, heldValue [, unregisterToken])`.
    ///
    /// Enforces all ECMA-262 §26.2.3.2 invariants:
    /// - `CanBeHeldWeakly(target)` must be `true`.
    /// - `SameValue(target, heldValue)` must be `false`.
    /// - If `unregister_token` is `Some((tok, tok_kind))`, `CanBeHeldWeakly(tok)` must be `true`.
    pub fn register(
        &mut self,
        registry_id: RegistryId,
        target: GcObjId,
        target_kind: WeakTargetKind,
        held_value: HeldValue,
        unregister_token: Option<(GcObjId, WeakTargetKind)>,
        epoch: JobEpoch,
    ) -> Result<u64, WeakGcError> {
        if !target_kind.can_be_held_weakly() {
            return Err(WeakGcError::InvalidWeakTarget(target_kind));
        }
        if held_value.as_obj_id() == Some(target) {
            return Err(WeakGcError::TargetAndHeldValueIdentical(target));
        }
        let token_id = match unregister_token {
            Some((tok, kind)) => {
                if !kind.can_be_held_weakly() {
                    return Err(WeakGcError::InvalidUnregisterToken(kind));
                }
                Some(tok)
            }
            None => None,
        };
        let registry = self
            .registries
            .get_mut(&registry_id)
            .ok_or(WeakGcError::UnknownRegistry(registry_id))?;
        let seq = self.next_cell_seq;
        self.next_cell_seq = self.next_cell_seq.saturating_add(1);
        registry.cells.push(FinalizationCell {
            cell_seq: seq,
            weak_target: Some(target),
            held_value,
            unregister_token: token_id,
            registered_epoch: epoch,
        });
        registry.total_registered = registry.total_registered.saturating_add(1);
        Ok(seq)
    }

    /// Implements `FinalizationRegistry.prototype.unregister(unregisterToken)`.
    ///
    /// Removes all cells whose `unregister_token == Some(token)` and returns
    /// `Ok(true)` if at least one cell was removed, `Ok(false)` otherwise.
    pub fn unregister(
        &mut self,
        registry_id: RegistryId,
        token: GcObjId,
        token_kind: WeakTargetKind,
    ) -> Result<bool, WeakGcError> {
        if !token_kind.can_be_held_weakly() {
            return Err(WeakGcError::InvalidUnregisterToken(token_kind));
        }
        let registry = self
            .registries
            .get_mut(&registry_id)
            .ok_or(WeakGcError::UnknownRegistry(registry_id))?;
        let before = registry.cells.len();
        registry
            .cells
            .retain(|cell| cell.unregister_token != Some(token));
        let removed = before - registry.cells.len();
        if removed > 0 {
            registry.total_unregistered = registry
                .total_unregistered
                .saturating_add(removed as u64);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Collects all `GcObjId`s referenced by `held_value` fields of active cells
    /// and pending jobs, so the GC marker keeps them alive until finalization
    /// callbacks have consumed them.
    pub fn collect_held_value_roots(&self) -> Vec<GcObjId> {
        let mut roots = Vec::new();
        for registry in self.registries.values() {
            for cell in &registry.cells {
                if let Some(id) = cell.held_value.as_obj_id() {
                    roots.push(id);
                }
            }
        }
        for job in &self.pending_jobs {
            if let Some(id) = job.held_value.as_obj_id() {
                roots.push(id);
            }
        }
        roots
    }

    /// GC sweep hook: detects all cells whose `weak_target` is dead (not in
    /// `live_objects` and not in `kept_set`), marks their `weak_target = None`,
    /// enqueues `FinalizationJob`s in deterministic registration order, and
    /// clears dead `unregister_token`s on surviving cells.
    ///
    /// Returns the number of newly enqueued finalization jobs.
    pub fn sweep_and_enqueue(
        &mut self,
        live_objects: &HashSet<GcObjId>,
        kept_set: &KeepDuringJobSet,
    ) -> usize {
        let epoch = kept_set.current_epoch();
        let mut enqueued = 0usize;
        for registry in self.registries.values_mut() {
            let mut surviving = Vec::with_capacity(registry.cells.len());
            for mut cell in registry.cells.drain(..) {
                match cell.weak_target {
                    Some(target) if !live_objects.contains(&target) && !kept_set.contains(target) => {
                        self.pending_jobs.push_back(FinalizationJob {
                            registry_id: registry.id,
                            cleanup_callback: registry.cleanup_callback,
                            held_value: cell.held_value,
                            enqueued_epoch: epoch,
                        });
                        registry.total_finalized = registry.total_finalized.saturating_add(1);
                        enqueued += 1;
                    }
                    Some(_) => {
                        // Also clear dead unregister tokens so they cannot match recycled IDs.
                        if let Some(tok) = cell.unregister_token
                            && !live_objects.contains(&tok)
                            && !kept_set.contains(tok)
                        {
                            cell.unregister_token = None;
                        }
                        surviving.push(cell);
                    }
                    None => {}
                }
            }
            registry.cells = surviving;
        }
        enqueued
    }

    /// Pops the next queued `FinalizationJob` in FIFO order.
    pub fn poll_next_job(&mut self) -> Option<FinalizationJob> {
        self.pending_jobs.pop_front()
    }

    /// Drains all queued `FinalizationJob`s in FIFO order.
    pub fn drain_pending_jobs(&mut self) -> Vec<FinalizationJob> {
        self.pending_jobs.drain(..).collect()
    }

    /// Executes queued jobs belonging to `registry_id` via `runner`, guarding
    /// against re-entrant `cleanup_some` calls on the same registry.
    pub fn cleanup_some<F>(
        &mut self,
        registry_id: RegistryId,
        mut runner: F,
    ) -> Result<usize, WeakGcError>
    where
        F: FnMut(CallbackId, HeldValue),
    {
        {
            let reg = self
                .registries
                .get_mut(&registry_id)
                .ok_or(WeakGcError::UnknownRegistry(registry_id))?;
            if reg.in_cleanup_some {
                return Err(WeakGcError::ReentrantCleanupSome(registry_id));
            }
            reg.in_cleanup_some = true;
        }

        let mut matching = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.pending_jobs.len());
        while let Some(job) = self.pending_jobs.pop_front() {
            if job.registry_id == registry_id {
                matching.push(job);
            } else {
                remaining.push_back(job);
            }
        }
        self.pending_jobs = remaining;

        let count = matching.len();
        for job in matching {
            runner(job.cleanup_callback, job.held_value);
        }

        if let Some(reg) = self.registries.get_mut(&registry_id) {
            reg.in_cleanup_some = false;
        }
        Ok(count)
    }

    /// Returns the number of pending finalization jobs across all registries.
    #[inline]
    pub fn pending_job_count(&self) -> usize {
        self.pending_jobs.len()
    }

    /// Looks up a registry record by ID.
    pub fn get_registry(&self, id: RegistryId) -> Option<&FinalizationRegistryRecord> {
        self.registries.get(&id)
    }
}

/// Tri-color marking state of a heap object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GcColor {
    /// Unvisited / candidate for reclamation.
    White,
    /// Discovered live, outgoing edges not yet fully scanned.
    Gray,
    /// Live and all outgoing strong edges have been scanned.
    Black,
}

/// Generational age of a heap object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GcGeneration {
    /// Nursery / young generation.
    Young,
    /// Tenured / old generation.
    Old,
}

/// Write-barrier strategy for incremental/concurrent tri-color marking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarrierMode {
    /// Yuasa Snapshot-At-The-Beginning (deletion barrier: shades overwritten
    /// white reference gray).
    Satb,
    /// Dijkstra incremental insertion barrier (when writing a white child into
    /// a black parent, shades the child gray).
    Dijkstra,
    /// Hybrid barrier applying both SATB deletion and Dijkstra insertion
    /// protection plus generational remembered-set tracking.
    HybridIncremental,
}

/// Heap node stored inside `TriColorGcBarrier`.
#[derive(Debug, Clone)]
pub struct GcHeapObject {
    /// Unique object ID.
    pub id: GcObjId,
    /// Kind for weak-reference eligibility.
    pub kind: WeakTargetKind,
    /// Current tri-color mark state.
    pub color: GcColor,
    /// Generational age.
    pub generation: GcGeneration,
    /// Simulated allocation size in bytes.
    pub size_bytes: usize,
    /// Outgoing strong pointer slots (`slot_index -> target`).
    pub strong_slots: BTreeMap<u32, GcObjId>,
    /// Whether this object represents a `WeakMap` (linking to a `WeakMapId`).
    pub weak_map_id: Option<WeakMapId>,
}

/// Telemetry counters recorded by `TriColorGcBarrier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BarrierStats {
    /// Total write-barrier invocations.
    pub total_writes: u64,
    /// SATB shades triggered (overwritten white references saved).
    pub satb_shades: u64,
    /// Dijkstra shades triggered (white children written into black holders).
    pub dijkstra_shades: u64,
    /// Generational remembered-set insertions (old -> young).
    pub remembered_set_inserts: u64,
    /// Total objects scanned from the gray worklist.
    pub objects_scanned: u64,
}

/// Incremental tri-color GC marker with SATB/Dijkstra write barriers and a
/// generational remembered set.
#[derive(Debug, Clone)]
pub struct TriColorGcBarrier {
    mode: BarrierMode,
    marking_active: bool,
    objects: BTreeMap<GcObjId, GcHeapObject>,
    gray_worklist: VecDeque<GcObjId>,
    satb_buffer: Vec<GcObjId>,
    remembered_set: BTreeSet<GcObjId>,
    stats: BarrierStats,
}

impl TriColorGcBarrier {
    /// Creates a new tri-color barrier and heap graph with the given barrier mode.
    pub fn new(mode: BarrierMode) -> Self {
        Self {
            mode,
            marking_active: false,
            objects: BTreeMap::new(),
            gray_worklist: VecDeque::new(),
            satb_buffer: Vec::new(),
            remembered_set: BTreeSet::new(),
            stats: BarrierStats::default(),
        }
    }

    /// Returns the active barrier mode.
    #[inline]
    pub const fn mode(&self) -> BarrierMode {
        self.mode
    }

    /// Returns whether an incremental marking cycle is currently active.
    #[inline]
    pub const fn is_marking_active(&self) -> bool {
        self.marking_active
    }

    /// Allocates a new heap object. If marking is active, new allocations are
    /// allocated `Black` (allocate-black policy) to preserve SATB/Dijkstra
    /// invariants without missing newly created objects.
    pub fn allocate(
        &mut self,
        id: GcObjId,
        kind: WeakTargetKind,
        generation: GcGeneration,
        size_bytes: usize,
    ) {
        let color = if self.marking_active {
            GcColor::Black
        } else {
            GcColor::White
        };
        self.objects.insert(
            id,
            GcHeapObject {
                id,
                kind,
                color,
                generation,
                size_bytes,
                strong_slots: BTreeMap::new(),
                weak_map_id: None,
            },
        );
    }

    /// Associates a heap object with a `WeakMapId` so the ephemeron solver knows
    /// when the `WeakMap` container itself is reachable.
    pub fn attach_weak_map(&mut self, obj_id: GcObjId, map_id: WeakMapId) -> Result<(), WeakGcError> {
        let obj = self
            .objects
            .get_mut(&obj_id)
            .ok_or(WeakGcError::UnknownObject(obj_id))?;
        obj.weak_map_id = Some(map_id);
        Ok(())
    }

    /// Returns a reference to a heap object if present.
    pub fn get_object(&self, id: GcObjId) -> Option<&GcHeapObject> {
        self.objects.get(&id)
    }

    /// Returns the total number of objects currently in the heap.
    #[inline]
    pub fn object_count(&self) -> usize {
        self.objects.len()
    }

    /// Begins a tri-color marking cycle from `roots` and `kept_set`.
    pub fn begin_marking(
        &mut self,
        roots: &[GcObjId],
        kept_set: &KeepDuringJobSet,
    ) -> Result<(), WeakGcError> {
        if self.marking_active {
            return Err(WeakGcError::MarkingAlreadyActive);
        }
        for obj in self.objects.values_mut() {
            obj.color = GcColor::White;
        }
        self.gray_worklist.clear();
        self.satb_buffer.clear();
        self.marking_active = true;

        for &root in roots {
            self.shade_gray(root);
        }
        for kept in kept_set.export_roots() {
            self.shade_gray(kept);
        }
        Ok(())
    }

    /// Shades an object `Gray` if it exists and is currently `White`.
    pub fn shade_gray(&mut self, id: GcObjId) -> bool {
        if let Some(obj) = self.objects.get_mut(&id)
            && obj.color == GcColor::White
        {
            obj.color = GcColor::Gray;
            self.gray_worklist.push_back(id);
            return true;
        }
        false
    }

    /// Executes a field store `holder.strong_slots[slot] = new_val`, firing the
    /// configured SATB / Dijkstra / Hybrid write barrier and generational card
    /// recording.
    pub fn write_barrier_field_store(
        &mut self,
        holder: GcObjId,
        slot: u32,
        new_val: Option<GcObjId>,
    ) -> Result<Option<GcObjId>, WeakGcError> {
        if !self.objects.contains_key(&holder) {
            return Err(WeakGcError::UnknownObject(holder));
        }
        if let Some(target) = new_val
            && !self.objects.contains_key(&target)
        {
            return Err(WeakGcError::UnknownObject(target));
        }

        self.stats.total_writes = self.stats.total_writes.saturating_add(1);

        let (holder_color, holder_gen, old_val) = {
            let h = self
                .objects
                .get_mut(&holder)
                .ok_or(WeakGcError::UnknownObject(holder))?;
            let old = match new_val {
                Some(nv) => h.strong_slots.insert(slot, nv),
                None => h.strong_slots.remove(&slot),
            };
            (h.color, h.generation, old)
        };

        // Generational remembered set: old -> young edge.
        if holder_gen == GcGeneration::Old
            && let Some(nv) = new_val
            && let Some(child) = self.objects.get(&nv)
            && child.generation == GcGeneration::Young
            && self.remembered_set.insert(holder)
        {
            self.stats.remembered_set_inserts =
                self.stats.remembered_set_inserts.saturating_add(1);
        }

        if self.marking_active {
            // SATB deletion barrier: preserve overwritten white reference.
            if matches!(self.mode, BarrierMode::Satb | BarrierMode::HybridIncremental)
                && let Some(ov) = old_val
                && self.objects.get(&ov).map(|o| o.color) == Some(GcColor::White)
            {
                self.satb_buffer.push(ov);
                self.shade_gray(ov);
                self.stats.satb_shades = self.stats.satb_shades.saturating_add(1);
            }

            // Dijkstra insertion barrier: black holder -> white child must shade child gray.
            if matches!(
                self.mode,
                BarrierMode::Dijkstra | BarrierMode::HybridIncremental
            ) && holder_color == GcColor::Black
                && let Some(nv) = new_val
                && self.objects.get(&nv).map(|o| o.color) == Some(GcColor::White)
            {
                self.shade_gray(nv);
                self.stats.dijkstra_shades = self.stats.dijkstra_shades.saturating_add(1);
            }
        }

        Ok(old_val)
    }

    /// Advances incremental marking by up to `budget` gray objects.
    ///
    /// Returns the number of objects transitioned from `Gray` to `Black`.
    pub fn mark_step(&mut self, budget: usize) -> Result<usize, WeakGcError> {
        if !self.marking_active {
            return Err(WeakGcError::MarkingNotActive);
        }
        let mut scanned = 0usize;
        while scanned < budget {
            let Some(obj_id) = self.gray_worklist.pop_front() else {
                break;
            };
            let children: Vec<GcObjId> = match self.objects.get_mut(&obj_id) {
                Some(obj) => {
                    if obj.color != GcColor::Gray {
                        continue;
                    }
                    obj.color = GcColor::Black;
                    obj.strong_slots.values().copied().collect()
                }
                None => continue,
            };
            for child in children {
                self.shade_gray(child);
            }
            scanned += 1;
            self.stats.objects_scanned = self.stats.objects_scanned.saturating_add(1);
        }
        Ok(scanned)
    }

    /// Drains the entire gray worklist until empty.
    pub fn drain_gray_worklist(&mut self) -> Result<usize, WeakGcError> {
        let mut total = 0usize;
        while !self.gray_worklist.is_empty() {
            total += self.mark_step(usize::MAX)?;
        }
        Ok(total)
    }

    /// Verifies the strong tri-color invariant: no `Black` object holds a direct
    /// strong pointer to a `White` object.
    ///
    /// Note: Under pure `Satb`, a newly written `Black -> White` edge is legal
    /// as long as the white object is also reachable from some gray object (weak
    /// tri-color invariant). Under `Dijkstra` and `HybridIncremental`, the strong
    /// invariant holds strictly at every step.
    pub fn verify_strong_tri_color_invariant(&self) -> Result<(), WeakGcError> {
        for obj in self.objects.values() {
            if obj.color == GcColor::Black {
                for &target in obj.strong_slots.values() {
                    if let Some(child) = self.objects.get(&target)
                        && child.color == GcColor::White
                    {
                        return Err(WeakGcError::TriColorViolation {
                            black_holder: obj.id,
                            white_target: target,
                            mode: self.mode,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns the set of all currently marked (`Gray` or `Black`) object IDs.
    pub fn marked_objects(&self) -> HashSet<GcObjId> {
        self.objects
            .values()
            .filter(|o| o.color != GcColor::White)
            .map(|o| o.id)
            .collect()
    }

    /// Returns the set of `WeakMapId`s attached to currently marked heap objects.
    pub fn live_weak_map_ids(&self) -> HashSet<WeakMapId> {
        self.objects
            .values()
            .filter(|o| o.color != GcColor::White)
            .filter_map(|o| o.weak_map_id)
            .collect()
    }

    /// Sweeps all `White` objects from the heap and finishes the marking cycle.
    ///
    /// Returns the list of reclaimed `GcObjId`s in ascending order.
    pub fn finish_and_sweep(&mut self) -> Result<Vec<GcObjId>, WeakGcError> {
        if !self.marking_active {
            return Err(WeakGcError::MarkingNotActive);
        }
        let mut dead = Vec::new();
        for (&id, obj) in &self.objects {
            if obj.color == GcColor::White {
                dead.push(id);
            }
        }
        for &id in &dead {
            self.objects.remove(&id);
            self.remembered_set.remove(&id);
        }
        self.gray_worklist.clear();
        self.satb_buffer.clear();
        self.marking_active = false;
        Ok(dead)
    }

    /// Returns the generational remembered set (old-gen objects pointing to young-gen).
    pub fn remembered_set(&self) -> &BTreeSet<GcObjId> {
        &self.remembered_set
    }

    /// Returns cumulative barrier telemetry.
    #[inline]
    pub const fn stats(&self) -> BarrierStats {
        self.stats
    }

    /// Returns the number of objects currently waiting on the gray worklist.
    #[inline]
    pub fn gray_count(&self) -> usize {
        self.gray_worklist.len()
    }
}

/// Entry inside a `WeakMap` ephemeron table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EphemeronEntry {
    /// Ephemeron key (must be live alongside the `WeakMap` for `value` to be marked).
    pub key: GcObjId,
    /// Value kept alive iff both the `WeakMap` and `key` are live.
    pub value: GcObjId,
}

/// Result of running the fixpoint ephemeron liveness solver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EphemeronFixpointReport {
    /// Number of fixpoint iterations executed until convergence.
    pub iterations: usize,
    /// Total ephemeron values newly shaded and transitively traced.
    pub values_marked: usize,
    /// Total dead ephemeron entries pruned across all `WeakMap`s.
    pub entries_pruned: usize,
}

/// Fixpoint ephemeron (`WeakMap`) liveness solver.
///
/// Correctly resolves arbitrary ephemeron chains (`M1[k1] = k2`, `M2[k2] = v3`)
/// and rejects self-supporting dead cycles (`M[a] = b`, `M[b] = a` when neither
/// `a` nor `b` is externally reachable).
#[derive(Debug, Clone, Default)]
pub struct EphemeronSolver {
    weak_maps: BTreeMap<WeakMapId, BTreeMap<GcObjId, GcObjId>>,
}

impl EphemeronSolver {
    /// Creates an empty `EphemeronSolver`.
    pub fn new() -> Self {
        Self {
            weak_maps: BTreeMap::new(),
        }
    }

    /// Registers a `WeakMap` container.
    pub fn create_weak_map(&mut self, map_id: WeakMapId) {
        self.weak_maps.entry(map_id).or_default();
    }

    /// Inserts or updates an ephemeron `(key -> value)` mapping in `map_id`.
    pub fn set_entry(
        &mut self,
        map_id: WeakMapId,
        key: GcObjId,
        key_kind: WeakTargetKind,
        value: GcObjId,
    ) -> Result<(), WeakGcError> {
        if !key_kind.can_be_held_weakly() {
            return Err(WeakGcError::InvalidWeakTarget(key_kind));
        }
        self.weak_maps.entry(map_id).or_default().insert(key, value);
        Ok(())
    }

    /// Looks up `key` in `map_id`.
    pub fn get_entry(&self, map_id: WeakMapId, key: GcObjId) -> Option<GcObjId> {
        self.weak_maps.get(&map_id).and_then(|m| m.get(&key).copied())
    }

    /// Deletes `key` from `map_id`.
    pub fn delete_entry(&mut self, map_id: WeakMapId, key: GcObjId) -> bool {
        self.weak_maps
            .get_mut(&map_id)
            .and_then(|m| m.remove(&key))
            .is_some()
    }

    /// Returns the number of entries in `map_id`.
    pub fn map_len(&self, map_id: WeakMapId) -> usize {
        self.weak_maps.get(&map_id).map_or(0, BTreeMap::len)
    }

    /// Runs the iterative fixpoint ephemeron liveness algorithm against an active
    /// `TriColorGcBarrier`.
    ///
    /// In each iteration:
    /// 1. Drains the barrier's gray worklist so all strong reachability is closed.
    /// 2. Scans every live `WeakMap`: for every `(key, value)` where `key` is
    ///    marked (`Gray` or `Black`) and `value` is still `White`, shades `value`
    ///    `Gray`.
    /// 3. Repeats until an entire pass produces zero newly shaded values.
    pub fn solve_fixpoint(
        &self,
        barrier: &mut TriColorGcBarrier,
    ) -> Result<EphemeronFixpointReport, WeakGcError> {
        let mut iterations = 0usize;
        let mut values_marked = 0usize;

        loop {
            iterations += 1;
            barrier.drain_gray_worklist()?;
            let live_maps = barrier.live_weak_map_ids();
            let marked = barrier.marked_objects();
            let mut newly_shaded = Vec::new();

            for map_id in &live_maps {
                if let Some(entries) = self.weak_maps.get(map_id) {
                    for (&key, &val) in entries {
                        if marked.contains(&key) && !marked.contains(&val) {
                            newly_shaded.push(val);
                        }
                    }
                }
            }

            if newly_shaded.is_empty() {
                break;
            }

            for val in newly_shaded {
                if barrier.shade_gray(val) {
                    values_marked += 1;
                }
            }
        }

        Ok(EphemeronFixpointReport {
            iterations,
            values_marked,
            entries_pruned: 0,
        })
    }

    /// Prunes all ephemeron entries whose `WeakMap` is dead or whose `key` is
    /// not in `live_objects`. Returns the number of entries pruned.
    pub fn prune_dead_entries(
        &mut self,
        live_maps: &HashSet<WeakMapId>,
        live_objects: &HashSet<GcObjId>,
    ) -> usize {
        let mut pruned = 0usize;
        let dead_maps: Vec<WeakMapId> = self
            .weak_maps
            .keys()
            .copied()
            .filter(|id| !live_maps.contains(id))
            .collect();
        for map_id in dead_maps {
            if let Some(removed) = self.weak_maps.remove(&map_id) {
                pruned += removed.len();
            }
        }
        for entries in self.weak_maps.values_mut() {
            let before = entries.len();
            entries.retain(|k, _| live_objects.contains(k));
            pruned += before - entries.len();
        }
        pruned
    }
}

/// Summary report emitted by a full `WeakGcCoordinator` collection cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcCycleReport {
    /// Job epoch during which the cycle ran.
    pub epoch: JobEpoch,
    /// Number of surviving heap objects.
    pub surviving_objects: usize,
    /// Reclaimed heap object IDs.
    pub reclaimed_objects: Vec<GcObjId>,
    /// `WeakRef` cells cleared during the sweep.
    pub cleared_weak_refs: Vec<WeakRefId>,
    /// Number of `FinalizationRegistry` jobs enqueued.
    pub enqueued_finalizers: usize,
    /// Ephemeron fixpoint convergence report.
    pub ephemeron: EphemeronFixpointReport,
}

/// Unified coordinator tying together `KeepDuringJobSet`, `TriColorGcBarrier`,
/// `EphemeronSolver`, `WeakRefTable`, and `FinalizationRegistryTable`.
#[derive(Debug, Clone)]
pub struct WeakGcCoordinator {
    /// Current-turn kept-alive set.
    pub kept_set: KeepDuringJobSet,
    /// Active `WeakRef` table.
    pub weak_refs: WeakRefTable,
    /// Active `FinalizationRegistry` table.
    pub registries: FinalizationRegistryTable,
    /// Incremental tri-color barrier and heap graph.
    pub barrier: TriColorGcBarrier,
    /// Fixpoint `WeakMap` ephemeron solver.
    pub ephemerons: EphemeronSolver,
}

impl WeakGcCoordinator {
    /// Creates a new coordinator using the specified write-barrier mode.
    pub fn new(mode: BarrierMode) -> Self {
        Self {
            kept_set: KeepDuringJobSet::new(),
            weak_refs: WeakRefTable::new(),
            registries: FinalizationRegistryTable::new(),
            barrier: TriColorGcBarrier::new(mode),
            ephemerons: EphemeronSolver::new(),
        }
    }

    /// Executes a complete spec-exact GC cycle:
    /// 1. Starts marking from `roots`, `kept_set`, and `FinalizationRegistry`
    ///    held-value roots.
    /// 2. Solves ephemeron (`WeakMap`) fixpoint reachability.
    /// 3. Sweeps dead `WeakRef` targets and enqueues `FinalizationRegistry` jobs.
    /// 4. Prunes dead ephemeron entries and sweeps white heap objects.
    pub fn run_gc_cycle(&mut self, roots: &[GcObjId]) -> Result<GcCycleReport, WeakGcError> {
        let mut all_roots = Vec::with_capacity(roots.len() + 16);
        all_roots.extend_from_slice(roots);
        all_roots.extend(self.registries.collect_held_value_roots());

        self.barrier.begin_marking(&all_roots, &self.kept_set)?;
        let mut ephemeron_report = self.ephemerons.solve_fixpoint(&mut self.barrier)?;
        let live_objects = self.barrier.marked_objects();
        let live_maps = self.barrier.live_weak_map_ids();

        let cleared_weak_refs = self
            .weak_refs
            .sweep_dead_targets(&live_objects, &self.kept_set);
        let enqueued_finalizers = self
            .registries
            .sweep_and_enqueue(&live_objects, &self.kept_set);
        let pruned = self.ephemerons.prune_dead_entries(&live_maps, &live_objects);
        ephemeron_report.entries_pruned = pruned;

        let reclaimed_objects = self.barrier.finish_and_sweep()?;
        let surviving_objects = self.barrier.object_count();

        Ok(GcCycleReport {
            epoch: self.kept_set.current_epoch(),
            surviving_objects,
            reclaimed_objects,
            cleared_weak_refs,
            enqueued_finalizers,
            ephemeron: ephemeron_report,
        })
    }

    /// Ends the current ECMAScript job turn by invoking `ClearKeptObjects()`.
    pub fn end_job_turn(&mut self) -> usize {
        self.kept_set.clear_kept_objects()
    }
}


// ============================================================================
// SECTION 2: Superinstruction Bytecode Fuser & Dispatch Engine
// ============================================================================

/// Base (unfused) stack-machine bytecode instruction for `priti12`.
#[derive(Debug, Clone, PartialEq)]
pub enum BaseOp {
    /// No-operation.
    Nop,
    /// Push 64-bit signed integer constant.
    ConstInt(i64),
    /// Push IEEE-754 f64 constant.
    ConstFloat(f64),
    /// Push boolean constant.
    ConstBool(bool),
    /// Push `null`.
    ConstNull,
    /// Push `undefined`.
    ConstUndefined,
    /// Push interned string from constant pool by index.
    ConstStr(u32),
    /// Push local variable at slot index.
    LoadLocal(u16),
    /// Pop top of stack and store into local variable slot.
    StoreLocal(u16),
    /// Duplicate top of stack.
    Dup,
    /// Discard top of stack.
    Pop,
    /// Swap top two stack entries.
    Swap,
    /// Pop `b`, pop `a`, push `a + b` (integer or float or string concat).
    Add,
    /// Pop `b`, pop `a`, push `a - b`.
    Sub,
    /// Pop `b`, pop `a`, push `a * b`.
    Mul,
    /// Pop `b`, pop `a`, push `a / b`.
    Div,
    /// Pop `b`, pop `a`, push `a % b`.
    Mod,
    /// Unary numeric negation.
    Neg,
    /// Bitwise AND on 32-bit integers.
    BitAnd,
    /// Bitwise OR on 32-bit integers.
    BitOr,
    /// Bitwise XOR on 32-bit integers.
    BitXor,
    /// Pop `b`, pop `a`, push `a == b`.
    CmpEq,
    /// Pop `b`, pop `a`, push `a != b`.
    CmpNe,
    /// Pop `b`, pop `a`, push `a < b`.
    CmpLt,
    /// Pop `b`, pop `a`, push `a <= b`.
    CmpLe,
    /// Pop `b`, pop `a`, push `a > b`.
    CmpGt,
    /// Pop `b`, pop `a`, push `a >= b`.
    CmpGe,
    /// Relative signed jump: `pc = (pc as isize + 1 + offset) as usize`.
    Jump(i32),
    /// Pop condition; if falsy, jump by signed relative offset.
    JumpIfFalse(i32),
    /// Pop condition; if truthy, jump by signed relative offset.
    JumpIfTrue(i32),
    /// Unconditional backward loop jump: `pc = pc - distance`.
    JumpBack(u32),
    /// Increment local integer slot in-place by 1.
    IncLocal(u16),
    /// Decrement local integer slot in-place by 1.
    DecLocal(u16),
    /// Pop receiver object, push `receiver[string_pool[prop_idx]]`.
    GetProp(u32),
    /// Pop value, pop receiver, set `receiver[string_pool[prop_idx]] = value`, push value.
    SetProp(u32),
    /// Pop index, pop array, push `array[index]`.
    GetElem,
    /// Pop value, pop index, pop array, set `array[index] = value`, push value.
    SetElem,
    /// Call function with `argc` arguments: stack `[..., callee, arg0, ..., argN-1]`.
    Call(u8),
    /// Allocate a fresh empty object and push its handle.
    NewObject,
    /// Pop `count` elements and allocate an array, pushing its handle.
    NewArray(u16),
    /// Return top of stack from current chunk.
    Return,
    /// Halt execution cleanly, returning top of stack (or `Undefined` if empty).
    Halt,
}

impl BaseOp {
    /// Returns the absolute target PC if this instruction is a jump/branch.
    pub fn jump_target(&self, pc: usize) -> Option<usize> {
        match *self {
            Self::Jump(off) | Self::JumpIfFalse(off) | Self::JumpIfTrue(off) => {
                let target = (pc as isize) + 1 + (off as isize);
                if target >= 0 {
                    Some(target as usize)
                } else {
                    None
                }
            }
            Self::JumpBack(dist) => pc.checked_sub(dist as usize),
            _ => None,
        }
    }

    /// Returns `true` if this instruction terminates a basic block.
    #[inline]
    pub const fn is_terminator(&self) -> bool {
        matches!(
            self,
            Self::Jump(_)
                | Self::JumpIfFalse(_)
                | Self::JumpIfTrue(_)
                | Self::JumpBack(_)
                | Self::Return
                | Self::Halt
        )
    }
}

/// Fused superinstruction opcode set combining hot bytecode sequences into
/// single-dispatch instructions.
#[derive(Debug, Clone, PartialEq)]
pub enum SuperOp {
    /// Unfused single base instruction.
    Base(BaseOp),
    /// `LoadLocal(a) + LoadLocal(b) + Add`
    LoadLocalLoadLocalAdd(u16, u16),
    /// `LoadLocal(a) + LoadLocal(b) + Sub`
    LoadLocalLoadLocalSub(u16, u16),
    /// `LoadLocal(a) + LoadLocal(b) + Mul`
    LoadLocalLoadLocalMul(u16, u16),
    /// `LoadLocal(slot) + ConstInt(imm) + Add`
    LoadLocalConstIntAdd(u16, i64),
    /// `LoadLocal(slot) + ConstInt(imm) + Sub`
    LoadLocalConstIntSub(u16, i64),
    /// `LoadLocal(slot) + ConstInt(imm) + CmpLt + JumpIfFalse(rel_offset)`
    LoadLocalConstIntCmpLtJumpIfFalse(u16, i64, i32),
    /// `LoadLocal(slot) + ConstInt(imm) + CmpLe + JumpIfFalse(rel_offset)`
    LoadLocalConstIntCmpLeJumpIfFalse(u16, i64, i32),
    /// `LoadLocal(a) + LoadLocal(b) + CmpLt + JumpIfFalse(rel_offset)`
    LoadLocalLoadLocalCmpLtJumpIfFalse(u16, u16, i32),
    /// `LoadLocal(a) + LoadLocal(b) + CmpGe + JumpIfFalse(rel_offset)`
    LoadLocalLoadLocalCmpGeJumpIfFalse(u16, u16, i32),
    /// `GetProp(prop_idx) + Call(argc)`
    GetPropCall(u32, u8),
    /// `LoadLocal(slot) + GetProp(prop_idx) + Call(argc)`
    LoadLocalGetPropCall(u16, u32, u8),
    /// `IncLocal(slot) + JumpBack(distance)`
    IncLocalJumpBack(u16, u32),
    /// `DecLocal(slot) + JumpBack(distance)`
    DecLocalJumpBack(u16, u32),
    /// `LoadLocal(src) + StoreLocal(dst)`
    LoadLocalStoreLocal(u16, u16),
    /// `ConstInt(imm) + StoreLocal(dst)`
    ConstIntStoreLocal(i64, u16),
    /// `Add + StoreLocal(dst)`
    AddStoreLocal(u16),
    /// `LoadLocal(slot) + ConstInt(1) + Add + StoreLocal(slot)`
    LoadLocalIncStoreLocal(u16),
    /// `LoadLocal(arr_slot) + LoadLocal(idx_slot) + GetElem`
    LoadLocalLoadLocalGetElem(u16, u16),
}

impl SuperOp {
    /// Returns a static human-readable mnemonic for profiling and disassembly.
    pub const fn mnemonic(&self) -> &'static str {
        match self {
            Self::Base(op) => match op {
                BaseOp::Nop => "NOP",
                BaseOp::ConstInt(_) => "CONST_INT",
                BaseOp::ConstFloat(_) => "CONST_FLOAT",
                BaseOp::ConstBool(_) => "CONST_BOOL",
                BaseOp::ConstNull => "CONST_NULL",
                BaseOp::ConstUndefined => "CONST_UNDEF",
                BaseOp::ConstStr(_) => "CONST_STR",
                BaseOp::LoadLocal(_) => "LOAD_LOCAL",
                BaseOp::StoreLocal(_) => "STORE_LOCAL",
                BaseOp::Dup => "DUP",
                BaseOp::Pop => "POP",
                BaseOp::Swap => "SWAP",
                BaseOp::Add => "ADD",
                BaseOp::Sub => "SUB",
                BaseOp::Mul => "MUL",
                BaseOp::Div => "DIV",
                BaseOp::Mod => "MOD",
                BaseOp::Neg => "NEG",
                BaseOp::BitAnd => "BIT_AND",
                BaseOp::BitOr => "BIT_OR",
                BaseOp::BitXor => "BIT_XOR",
                BaseOp::CmpEq => "CMP_EQ",
                BaseOp::CmpNe => "CMP_NE",
                BaseOp::CmpLt => "CMP_LT",
                BaseOp::CmpLe => "CMP_LE",
                BaseOp::CmpGt => "CMP_GT",
                BaseOp::CmpGe => "CMP_GE",
                BaseOp::Jump(_) => "JUMP",
                BaseOp::JumpIfFalse(_) => "JUMP_IF_FALSE",
                BaseOp::JumpIfTrue(_) => "JUMP_IF_TRUE",
                BaseOp::JumpBack(_) => "JUMP_BACK",
                BaseOp::IncLocal(_) => "INC_LOCAL",
                BaseOp::DecLocal(_) => "DEC_LOCAL",
                BaseOp::GetProp(_) => "GET_PROP",
                BaseOp::SetProp(_) => "SET_PROP",
                BaseOp::GetElem => "GET_ELEM",
                BaseOp::SetElem => "SET_ELEM",
                BaseOp::Call(_) => "CALL",
                BaseOp::NewObject => "NEW_OBJECT",
                BaseOp::NewArray(_) => "NEW_ARRAY",
                BaseOp::Return => "RETURN",
                BaseOp::Halt => "HALT",
            },
            Self::LoadLocalLoadLocalAdd(_, _) => "SUPER_LL_ADD",
            Self::LoadLocalLoadLocalSub(_, _) => "SUPER_LL_SUB",
            Self::LoadLocalLoadLocalMul(_, _) => "SUPER_LL_MUL",
            Self::LoadLocalConstIntAdd(_, _) => "SUPER_LC_ADD",
            Self::LoadLocalConstIntSub(_, _) => "SUPER_LC_SUB",
            Self::LoadLocalConstIntCmpLtJumpIfFalse(_, _, _) => "SUPER_LC_CMPLT_JIF",
            Self::LoadLocalConstIntCmpLeJumpIfFalse(_, _, _) => "SUPER_LC_CMPLE_JIF",
            Self::LoadLocalLoadLocalCmpLtJumpIfFalse(_, _, _) => "SUPER_LL_CMPLT_JIF",
            Self::LoadLocalLoadLocalCmpGeJumpIfFalse(_, _, _) => "SUPER_LL_CMPGE_JIF",
            Self::GetPropCall(_, _) => "SUPER_GETPROP_CALL",
            Self::LoadLocalGetPropCall(_, _, _) => "SUPER_L_GETPROP_CALL",
            Self::IncLocalJumpBack(_, _) => "SUPER_INC_JUMPBACK",
            Self::DecLocalJumpBack(_, _) => "SUPER_DEC_JUMPBACK",
            Self::LoadLocalStoreLocal(_, _) => "SUPER_MOV_LOCAL",
            Self::ConstIntStoreLocal(_, _) => "SUPER_CONST_STORE",
            Self::AddStoreLocal(_) => "SUPER_ADD_STORE",
            Self::LoadLocalIncStoreLocal(_) => "SUPER_INC_STORE",
            Self::LoadLocalLoadLocalGetElem(_, _) => "SUPER_LL_GETELEM",
        }
    }

    /// Returns `true` if this opcode is a fused superinstruction.
    #[inline]
    pub const fn is_super(&self) -> bool {
        !matches!(self, Self::Base(_))
    }
}

/// Errors produced during bytecode validation, fusion, or execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SuperVmError {
    /// Jump target points outside `[0, code.len()]`.
    JumpOutOfBounds {
        /// PC of the jumping instruction.
        from_pc: usize,
        /// Computed out-of-bounds target.
        target_pc: isize,
    },
    /// Relocated jump target did not map to a valid fused instruction boundary.
    RelocationTargetMismatch {
        /// Original bytecode PC of the jump target.
        original_target: usize,
    },
    /// Operand stack underflow.
    StackUnderflow {
        /// PC where underflow occurred.
        pc: usize,
    },
    /// Local variable index out of bounds.
    InvalidLocalSlot {
        /// Slot index requested.
        slot: u16,
        /// Configured local count.
        local_count: u16,
    },
    /// String pool index out of bounds.
    InvalidStringIndex(u32),
    /// Division or modulo by zero on integer operands.
    DivisionByZero,
    /// Invalid callee for `Call` instruction.
    NotCallable(String),
    /// Unknown native host function ID.
    UnknownNativeFn(u32),
    /// Property access on non-object value.
    NotAnObject(String),
    /// Element access on non-array value.
    NotAnArray(String),
    /// Execution exceeded the configured step/gas budget.
    StepLimitExceeded(u64),
    /// Unfused and fused executions diverged during equivalence verification.
    EquivalenceMismatch {
        /// Description of the divergence.
        detail: String,
    },
}

impl fmt::Display for SuperVmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::JumpOutOfBounds { from_pc, target_pc } => {
                write!(f, "jump at pc {} targets out-of-bounds pc {}", from_pc, target_pc)
            }
            Self::RelocationTargetMismatch { original_target } => {
                write!(
                    f,
                    "original jump target pc {} does not align with a fused instruction boundary",
                    original_target
                )
            }
            Self::StackUnderflow { pc } => write!(f, "stack underflow at pc {}", pc),
            Self::InvalidLocalSlot { slot, local_count } => {
                write!(f, "invalid local slot {} (local_count={})", slot, local_count)
            }
            Self::InvalidStringIndex(idx) => write!(f, "invalid string pool index {}", idx),
            Self::DivisionByZero => write!(f, "integer division by zero"),
            Self::NotCallable(desc) => write!(f, "value is not callable: {}", desc),
            Self::UnknownNativeFn(id) => write!(f, "unknown native function id {}", id),
            Self::NotAnObject(desc) => write!(f, "value is not an object: {}", desc),
            Self::NotAnArray(desc) => write!(f, "value is not an array: {}", desc),
            Self::StepLimitExceeded(limit) => write!(f, "execution exceeded step limit {}", limit),
            Self::EquivalenceMismatch { detail } => {
                write!(f, "unfused vs fused equivalence mismatch: {}", detail)
            }
        }
    }
}

impl std::error::Error for SuperVmError {}

/// Unfused bytecode chunk ready for execution or superinstruction fusion.
#[derive(Debug, Clone)]
pub struct BytecodeChunk {
    /// Name of the function or script.
    pub name: String,
    /// Number of local variable slots allocated for this chunk.
    pub local_count: u16,
    /// Interned string constant pool.
    pub strings: Vec<String>,
    /// Unfused bytecode instructions.
    pub code: Vec<BaseOp>,
}

impl BytecodeChunk {
    /// Creates an empty `BytecodeChunk`.
    pub fn new(name: impl Into<String>, local_count: u16) -> Self {
        Self {
            name: name.into(),
            local_count,
            strings: Vec::new(),
            code: Vec::new(),
        }
    }

    /// Interns a string in the constant pool and returns its index.
    pub fn intern_string(&mut self, s: impl Into<String>) -> u32 {
        let s = s.into();
        if let Some(pos) = self.strings.iter().position(|existing| existing == &s) {
            return pos as u32;
        }
        let idx = self.strings.len() as u32;
        self.strings.push(s);
        idx
    }

    /// Appends a `BaseOp` and returns its PC.
    pub fn emit(&mut self, op: BaseOp) -> usize {
        let pc = self.code.len();
        self.code.push(op);
        pc
    }

    /// Validates all jump targets and local/string indices in the chunk.
    pub fn validate(&self) -> Result<(), SuperVmError> {
        let len = self.code.len();
        for (pc, op) in self.code.iter().enumerate() {
            match *op {
                BaseOp::Jump(off) | BaseOp::JumpIfFalse(off) | BaseOp::JumpIfTrue(off) => {
                    let target = (pc as isize) + 1 + (off as isize);
                    if target < 0 || (target as usize) > len {
                        return Err(SuperVmError::JumpOutOfBounds {
                            from_pc: pc,
                            target_pc: target,
                        });
                    }
                }
                BaseOp::JumpBack(dist) => {
                    if (dist as usize) > pc {
                        return Err(SuperVmError::JumpOutOfBounds {
                            from_pc: pc,
                            target_pc: (pc as isize) - (dist as isize),
                        });
                    }
                }
                BaseOp::LoadLocal(slot)
                | BaseOp::StoreLocal(slot)
                | BaseOp::IncLocal(slot)
                | BaseOp::DecLocal(slot) => {
                    if slot >= self.local_count {
                        return Err(SuperVmError::InvalidLocalSlot {
                            slot,
                            local_count: self.local_count,
                        });
                    }
                }
                BaseOp::ConstStr(idx) | BaseOp::GetProp(idx) | BaseOp::SetProp(idx)
                    if (idx as usize) >= self.strings.len() =>
                {
                    return Err(SuperVmError::InvalidStringIndex(idx));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Computes the set of all basic-block leader PCs (PC 0, jump targets, and
    /// fallthrough instructions immediately following terminators).
    pub fn compute_jump_targets(&self) -> BTreeSet<usize> {
        let mut targets = BTreeSet::new();
        for (pc, op) in self.code.iter().enumerate() {
            if let Some(t) = op.jump_target(pc) {
                targets.insert(t);
            }
        }
        targets
    }

    /// Formats a human-readable disassembly listing.
    pub fn disassemble(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "== BytecodeChunk '{}' (locals={}) ==", self.name, self.local_count);
        for (pc, op) in self.code.iter().enumerate() {
            let _ = writeln!(out, "  {:04}: {:?}", pc, op);
        }
        out
    }
}

/// Configuration flags for `SuperinstructionFuser`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FusionConfig {
    /// Fuse arithmetic local/constant patterns (`LL_ADD`, `LC_ADD`, etc.).
    pub enable_arith_fusion: bool,
    /// Fuse compare-and-branch patterns (`LC_CMPLT_JIF`, `LL_CMPLT_JIF`, etc.).
    pub enable_branch_fusion: bool,
    /// Fuse property-load + call patterns (`GETPROP_CALL`, `L_GETPROP_CALL`).
    pub enable_call_fusion: bool,
    /// Fuse loop-tail patterns (`INC_JUMPBACK`, `DEC_JUMPBACK`).
    pub enable_loop_fusion: bool,
    /// Fuse local move/store patterns (`MOV_LOCAL`, `CONST_STORE`, `ADD_STORE`).
    pub enable_store_fusion: bool,
}

impl Default for FusionConfig {
    fn default() -> Self {
        Self {
            enable_arith_fusion: true,
            enable_branch_fusion: true,
            enable_call_fusion: true,
            enable_loop_fusion: true,
            enable_store_fusion: true,
        }
    }
}

/// Detailed telemetry report from a `SuperinstructionFuser` pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FusionReport {
    /// Instruction count before fusion.
    pub original_len: usize,
    /// Instruction count after fusion.
    pub fused_len: usize,
    /// Total number of superinstructions emitted.
    pub super_ops_emitted: usize,
    /// Number of candidate fusions blocked because an interior PC was a jump target.
    pub blocked_by_jump_target: usize,
    /// Per-superinstruction mnemonic match counts.
    pub pattern_counts: BTreeMap<String, usize>,
}

impl FusionReport {
    /// Returns the instruction count reduction ratio in `[0.0, 1.0)`.
    pub fn reduction_ratio(&self) -> f64 {
        if self.original_len == 0 {
            return 0.0;
        }
        let saved = self.original_len.saturating_sub(self.fused_len);
        (saved as f64) / (self.original_len as f64)
    }
}

/// Output of `SuperinstructionFuser`: fused bytecode with relocated jumps and
/// exact source-PC mapping.
#[derive(Debug, Clone)]
pub struct FusedChunk {
    /// Name inherited from the original `BytecodeChunk`.
    pub name: String,
    /// Number of local variable slots.
    pub local_count: u16,
    /// Interned string constant pool.
    pub strings: Vec<String>,
    /// Fused superinstruction stream.
    pub code: Vec<SuperOp>,
    /// Maps each `fused_pc` to its starting `original_pc`.
    pub fused_to_orig_pc: Vec<usize>,
    /// Maps each original instruction boundary PC that starts a fused op to its `fused_pc`.
    pub orig_to_fused_pc: BTreeMap<usize, usize>,
    /// Telemetry report for this fusion pass.
    pub report: FusionReport,
}

impl FusedChunk {
    /// Formats a human-readable disassembly of the fused chunk.
    pub fn disassemble(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "== FusedChunk '{}' (locals={}, orig={}, fused={}) ==",
            self.name, self.local_count, self.report.original_len, self.report.fused_len
        );
        for (pc, op) in self.code.iter().enumerate() {
            let orig = self.fused_to_orig_pc.get(pc).copied().unwrap_or(0);
            let _ = writeln!(out, "  {:04} [orig {:04}]: {} ({:?})", pc, orig, op.mnemonic(), op);
        }
        out
    }
}

/// Pending jump relocation recorded during the first pass of fusion.
#[derive(Debug, Clone, Copy)]
enum PendingJumpKind {
    BaseJump,
    BaseJumpIfFalse,
    BaseJumpIfTrue,
    BaseJumpBack,
    SuperLcCmpLtJif,
    SuperLcCmpLeJif,
    SuperLlCmpLtJif,
    SuperLlCmpGeJif,
    SuperIncJumpBack,
    SuperDecJumpBack,
}

#[derive(Debug, Clone, Copy)]
struct PendingJump {
    fused_pc: usize,
    original_target_pc: usize,
    kind: PendingJumpKind,
}

/// Peephole superinstruction fuser with basic-block jump-target preservation
/// and exact jump-offset relocation.
#[derive(Debug, Clone)]
pub struct SuperinstructionFuser {
    config: FusionConfig,
}

impl Default for SuperinstructionFuser {
    fn default() -> Self {
        Self::new(FusionConfig::default())
    }
}

impl SuperinstructionFuser {
    /// Creates a fuser with the given `FusionConfig`.
    pub fn new(config: FusionConfig) -> Self {
        Self { config }
    }

    /// Fuses hot bytecode sequences in `chunk`, preserving all jump targets and
    /// relocating all relative and backward jump offsets.
    pub fn fuse(&self, chunk: &BytecodeChunk) -> Result<FusedChunk, SuperVmError> {
        chunk.validate()?;
        let jump_targets = chunk.compute_jump_targets();
        let ops = &chunk.code;
        let len = ops.len();

        let mut fused_code: Vec<SuperOp> = Vec::with_capacity(len);
        let mut fused_to_orig_pc: Vec<usize> = Vec::with_capacity(len);
        let mut orig_to_fused_pc: BTreeMap<usize, usize> = BTreeMap::new();
        let mut pending_jumps: Vec<PendingJump> = Vec::new();
        let mut pattern_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut super_ops_emitted = 0usize;
        let mut blocked_by_jump_target = 0usize;

        let mut pc = 0usize;
        while pc < len {
            let fused_pc = fused_code.len();
            orig_to_fused_pc.insert(pc, fused_pc);
            fused_to_orig_pc.push(pc);

            let interior_clear = |span: usize| -> bool {
                for k in 1..span {
                    if jump_targets.contains(&(pc + k)) {
                        return false;
                    }
                }
                true
            };

            // Try 4-instruction patterns first (greedy longest match).
            if pc + 4 <= len {
                // Pattern: LoadLocal(a) + ConstInt(imm) + CmpLt + JumpIfFalse(off)
                if self.config.enable_branch_fusion {
                    if let (
                        BaseOp::LoadLocal(slot),
                        BaseOp::ConstInt(imm),
                        BaseOp::CmpLt,
                        BaseOp::JumpIfFalse(_),
                    ) = (&ops[pc], &ops[pc + 1], &ops[pc + 2], &ops[pc + 3])
                    {
                        if interior_clear(4) {
                            let target = ops[pc + 3].jump_target(pc + 3).ok_or(
                                SuperVmError::JumpOutOfBounds {
                                    from_pc: pc + 3,
                                    target_pc: -1,
                                },
                            )?;
                            let op = SuperOp::LoadLocalConstIntCmpLtJumpIfFalse(*slot, *imm, 0);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            pending_jumps.push(PendingJump {
                                fused_pc,
                                original_target_pc: target,
                                kind: PendingJumpKind::SuperLcCmpLtJif,
                            });
                            super_ops_emitted += 1;
                            pc += 4;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }

                    // Pattern: LoadLocal(a) + ConstInt(imm) + CmpLe + JumpIfFalse(off)
                    if let (
                        BaseOp::LoadLocal(slot),
                        BaseOp::ConstInt(imm),
                        BaseOp::CmpLe,
                        BaseOp::JumpIfFalse(_),
                    ) = (&ops[pc], &ops[pc + 1], &ops[pc + 2], &ops[pc + 3])
                    {
                        if interior_clear(4) {
                            let target = ops[pc + 3].jump_target(pc + 3).ok_or(
                                SuperVmError::JumpOutOfBounds {
                                    from_pc: pc + 3,
                                    target_pc: -1,
                                },
                            )?;
                            let op = SuperOp::LoadLocalConstIntCmpLeJumpIfFalse(*slot, *imm, 0);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            pending_jumps.push(PendingJump {
                                fused_pc,
                                original_target_pc: target,
                                kind: PendingJumpKind::SuperLcCmpLeJif,
                            });
                            super_ops_emitted += 1;
                            pc += 4;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }

                    // Pattern: LoadLocal(a) + LoadLocal(b) + CmpLt + JumpIfFalse(off)
                    if let (
                        BaseOp::LoadLocal(a),
                        BaseOp::LoadLocal(b),
                        BaseOp::CmpLt,
                        BaseOp::JumpIfFalse(_),
                    ) = (&ops[pc], &ops[pc + 1], &ops[pc + 2], &ops[pc + 3])
                    {
                        if interior_clear(4) {
                            let target = ops[pc + 3].jump_target(pc + 3).ok_or(
                                SuperVmError::JumpOutOfBounds {
                                    from_pc: pc + 3,
                                    target_pc: -1,
                                },
                            )?;
                            let op = SuperOp::LoadLocalLoadLocalCmpLtJumpIfFalse(*a, *b, 0);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            pending_jumps.push(PendingJump {
                                fused_pc,
                                original_target_pc: target,
                                kind: PendingJumpKind::SuperLlCmpLtJif,
                            });
                            super_ops_emitted += 1;
                            pc += 4;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }

                    // Pattern: LoadLocal(a) + LoadLocal(b) + CmpGe + JumpIfFalse(off)
                    if let (
                        BaseOp::LoadLocal(a),
                        BaseOp::LoadLocal(b),
                        BaseOp::CmpGe,
                        BaseOp::JumpIfFalse(_),
                    ) = (&ops[pc], &ops[pc + 1], &ops[pc + 2], &ops[pc + 3])
                    {
                        if interior_clear(4) {
                            let target = ops[pc + 3].jump_target(pc + 3).ok_or(
                                SuperVmError::JumpOutOfBounds {
                                    from_pc: pc + 3,
                                    target_pc: -1,
                                },
                            )?;
                            let op = SuperOp::LoadLocalLoadLocalCmpGeJumpIfFalse(*a, *b, 0);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            pending_jumps.push(PendingJump {
                                fused_pc,
                                original_target_pc: target,
                                kind: PendingJumpKind::SuperLlCmpGeJif,
                            });
                            super_ops_emitted += 1;
                            pc += 4;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }
                }

                // Pattern: LoadLocal(x) + ConstInt(1) + Add + StoreLocal(x)
                if self.config.enable_store_fusion
                    && let (
                        BaseOp::LoadLocal(a),
                        BaseOp::ConstInt(1),
                        BaseOp::Add,
                        BaseOp::StoreLocal(b),
                    ) = (&ops[pc], &ops[pc + 1], &ops[pc + 2], &ops[pc + 3])
                    && a == b
                {
                    if interior_clear(4) {
                        let op = SuperOp::LoadLocalIncStoreLocal(*a);
                        *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                        fused_code.push(op);
                        super_ops_emitted += 1;
                        pc += 4;
                        continue;
                    } else {
                        blocked_by_jump_target += 1;
                    }
                }
            }

            // Try 3-instruction patterns.
            if pc + 3 <= len {
                // Pattern: LoadLocal(slot) + GetProp(prop) + Call(argc)
                if self.config.enable_call_fusion
                    && let (BaseOp::LoadLocal(slot), BaseOp::GetProp(prop), BaseOp::Call(argc)) =
                        (&ops[pc], &ops[pc + 1], &ops[pc + 2])
                {
                    if interior_clear(3) {
                        let op = SuperOp::LoadLocalGetPropCall(*slot, *prop, *argc);
                        *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                        fused_code.push(op);
                        super_ops_emitted += 1;
                        pc += 3;
                        continue;
                    } else {
                        blocked_by_jump_target += 1;
                    }
                }

                if self.config.enable_arith_fusion {
                    // LoadLocal(a) + LoadLocal(b) + Add/Sub/Mul/GetElem
                    if let (BaseOp::LoadLocal(a), BaseOp::LoadLocal(b), third) =
                        (&ops[pc], &ops[pc + 1], &ops[pc + 2])
                    {
                        let candidate = match third {
                            BaseOp::Add => Some(SuperOp::LoadLocalLoadLocalAdd(*a, *b)),
                            BaseOp::Sub => Some(SuperOp::LoadLocalLoadLocalSub(*a, *b)),
                            BaseOp::Mul => Some(SuperOp::LoadLocalLoadLocalMul(*a, *b)),
                            BaseOp::GetElem => Some(SuperOp::LoadLocalLoadLocalGetElem(*a, *b)),
                            _ => None,
                        };
                        if let Some(op) = candidate {
                            if interior_clear(3) {
                                *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                                fused_code.push(op);
                                super_ops_emitted += 1;
                                pc += 3;
                                continue;
                            } else {
                                blocked_by_jump_target += 1;
                            }
                        }
                    }

                    // LoadLocal(slot) + ConstInt(imm) + Add/Sub
                    if let (BaseOp::LoadLocal(slot), BaseOp::ConstInt(imm), third) =
                        (&ops[pc], &ops[pc + 1], &ops[pc + 2])
                    {
                        let candidate = match third {
                            BaseOp::Add => Some(SuperOp::LoadLocalConstIntAdd(*slot, *imm)),
                            BaseOp::Sub => Some(SuperOp::LoadLocalConstIntSub(*slot, *imm)),
                            _ => None,
                        };
                        if let Some(op) = candidate {
                            if interior_clear(3) {
                                *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                                fused_code.push(op);
                                super_ops_emitted += 1;
                                pc += 3;
                                continue;
                            } else {
                                blocked_by_jump_target += 1;
                            }
                        }
                    }
                }
            }

            // Try 2-instruction patterns.
            if pc + 2 <= len {
                // GetProp(prop) + Call(argc)
                if self.config.enable_call_fusion
                    && let (BaseOp::GetProp(prop), BaseOp::Call(argc)) = (&ops[pc], &ops[pc + 1])
                {
                    if interior_clear(2) {
                        let op = SuperOp::GetPropCall(*prop, *argc);
                        *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                        fused_code.push(op);
                        super_ops_emitted += 1;
                        pc += 2;
                        continue;
                    } else {
                        blocked_by_jump_target += 1;
                    }
                }

                // IncLocal(slot) + JumpBack(dist) / DecLocal(slot) + JumpBack(dist)
                if self.config.enable_loop_fusion {
                    if let (BaseOp::IncLocal(slot), BaseOp::JumpBack(_)) = (&ops[pc], &ops[pc + 1]) {
                        if interior_clear(2) {
                            let target = ops[pc + 1].jump_target(pc + 1).ok_or(
                                SuperVmError::JumpOutOfBounds {
                                    from_pc: pc + 1,
                                    target_pc: -1,
                                },
                            )?;
                            let op = SuperOp::IncLocalJumpBack(*slot, 0);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            pending_jumps.push(PendingJump {
                                fused_pc,
                                original_target_pc: target,
                                kind: PendingJumpKind::SuperIncJumpBack,
                            });
                            super_ops_emitted += 1;
                            pc += 2;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }

                    if let (BaseOp::DecLocal(slot), BaseOp::JumpBack(_)) = (&ops[pc], &ops[pc + 1]) {
                        if interior_clear(2) {
                            let target = ops[pc + 1].jump_target(pc + 1).ok_or(
                                SuperVmError::JumpOutOfBounds {
                                    from_pc: pc + 1,
                                    target_pc: -1,
                                },
                            )?;
                            let op = SuperOp::DecLocalJumpBack(*slot, 0);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            pending_jumps.push(PendingJump {
                                fused_pc,
                                original_target_pc: target,
                                kind: PendingJumpKind::SuperDecJumpBack,
                            });
                            super_ops_emitted += 1;
                            pc += 2;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }
                }

                // Store patterns: LoadLocal+StoreLocal, ConstInt+StoreLocal, Add+StoreLocal
                if self.config.enable_store_fusion {
                    if let (BaseOp::LoadLocal(src), BaseOp::StoreLocal(dst)) =
                        (&ops[pc], &ops[pc + 1])
                    {
                        if interior_clear(2) {
                            let op = SuperOp::LoadLocalStoreLocal(*src, *dst);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            super_ops_emitted += 1;
                            pc += 2;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }
                    if let (BaseOp::ConstInt(imm), BaseOp::StoreLocal(dst)) =
                        (&ops[pc], &ops[pc + 1])
                    {
                        if interior_clear(2) {
                            let op = SuperOp::ConstIntStoreLocal(*imm, *dst);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            super_ops_emitted += 1;
                            pc += 2;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }
                    if let (BaseOp::Add, BaseOp::StoreLocal(dst)) = (&ops[pc], &ops[pc + 1]) {
                        if interior_clear(2) {
                            let op = SuperOp::AddStoreLocal(*dst);
                            *pattern_counts.entry(op.mnemonic().to_string()).or_insert(0) += 1;
                            fused_code.push(op);
                            super_ops_emitted += 1;
                            pc += 2;
                            continue;
                        } else {
                            blocked_by_jump_target += 1;
                        }
                    }
                }
            }

            // Fallback: emit unfused BaseOp and record jump relocation if needed.
            let op = ops[pc].clone();
            match op {
                BaseOp::Jump(_) => {
                    let target = op.jump_target(pc).ok_or(SuperVmError::JumpOutOfBounds {
                        from_pc: pc,
                        target_pc: -1,
                    })?;
                    pending_jumps.push(PendingJump {
                        fused_pc,
                        original_target_pc: target,
                        kind: PendingJumpKind::BaseJump,
                    });
                }
                BaseOp::JumpIfFalse(_) => {
                    let target = op.jump_target(pc).ok_or(SuperVmError::JumpOutOfBounds {
                        from_pc: pc,
                        target_pc: -1,
                    })?;
                    pending_jumps.push(PendingJump {
                        fused_pc,
                        original_target_pc: target,
                        kind: PendingJumpKind::BaseJumpIfFalse,
                    });
                }
                BaseOp::JumpIfTrue(_) => {
                    let target = op.jump_target(pc).ok_or(SuperVmError::JumpOutOfBounds {
                        from_pc: pc,
                        target_pc: -1,
                    })?;
                    pending_jumps.push(PendingJump {
                        fused_pc,
                        original_target_pc: target,
                        kind: PendingJumpKind::BaseJumpIfTrue,
                    });
                }
                BaseOp::JumpBack(_) => {
                    let target = op.jump_target(pc).ok_or(SuperVmError::JumpOutOfBounds {
                        from_pc: pc,
                        target_pc: -1,
                    })?;
                    pending_jumps.push(PendingJump {
                        fused_pc,
                        original_target_pc: target,
                        kind: PendingJumpKind::BaseJumpBack,
                    });
                }
                _ => {}
            }
            fused_code.push(SuperOp::Base(op));
            pc += 1;
        }

        // Map the synthetic end-of-chunk PC (`len`) so jumps to the end relocate cleanly.
        orig_to_fused_pc.insert(len, fused_code.len());

        // Pass 2: Relocate all jumps to exact fused PCs.
        for pj in pending_jumps {
            let new_target = *orig_to_fused_pc.get(&pj.original_target_pc).ok_or(
                SuperVmError::RelocationTargetMismatch {
                    original_target: pj.original_target_pc,
                },
            )?;
            let rel_offset = (new_target as isize) - (pj.fused_pc as isize) - 1;
            let rel_i32 = rel_offset as i32;

            match pj.kind {
                PendingJumpKind::BaseJump => {
                    fused_code[pj.fused_pc] = SuperOp::Base(BaseOp::Jump(rel_i32));
                }
                PendingJumpKind::BaseJumpIfFalse => {
                    fused_code[pj.fused_pc] = SuperOp::Base(BaseOp::JumpIfFalse(rel_i32));
                }
                PendingJumpKind::BaseJumpIfTrue => {
                    fused_code[pj.fused_pc] = SuperOp::Base(BaseOp::JumpIfTrue(rel_i32));
                }
                PendingJumpKind::BaseJumpBack => {
                    let dist = pj.fused_pc.checked_sub(new_target).ok_or(
                        SuperVmError::JumpOutOfBounds {
                            from_pc: pj.fused_pc,
                            target_pc: new_target as isize,
                        },
                    )?;
                    fused_code[pj.fused_pc] = SuperOp::Base(BaseOp::JumpBack(dist as u32));
                }
                PendingJumpKind::SuperLcCmpLtJif => {
                    if let SuperOp::LoadLocalConstIntCmpLtJumpIfFalse(s, imm, _) =
                        fused_code[pj.fused_pc]
                    {
                        fused_code[pj.fused_pc] =
                            SuperOp::LoadLocalConstIntCmpLtJumpIfFalse(s, imm, rel_i32);
                    }
                }
                PendingJumpKind::SuperLcCmpLeJif => {
                    if let SuperOp::LoadLocalConstIntCmpLeJumpIfFalse(s, imm, _) =
                        fused_code[pj.fused_pc]
                    {
                        fused_code[pj.fused_pc] =
                            SuperOp::LoadLocalConstIntCmpLeJumpIfFalse(s, imm, rel_i32);
                    }
                }
                PendingJumpKind::SuperLlCmpLtJif => {
                    if let SuperOp::LoadLocalLoadLocalCmpLtJumpIfFalse(a, b, _) =
                        fused_code[pj.fused_pc]
                    {
                        fused_code[pj.fused_pc] =
                            SuperOp::LoadLocalLoadLocalCmpLtJumpIfFalse(a, b, rel_i32);
                    }
                }
                PendingJumpKind::SuperLlCmpGeJif => {
                    if let SuperOp::LoadLocalLoadLocalCmpGeJumpIfFalse(a, b, _) =
                        fused_code[pj.fused_pc]
                    {
                        fused_code[pj.fused_pc] =
                            SuperOp::LoadLocalLoadLocalCmpGeJumpIfFalse(a, b, rel_i32);
                    }
                }
                PendingJumpKind::SuperIncJumpBack => {
                    let dist = pj.fused_pc.checked_sub(new_target).ok_or(
                        SuperVmError::JumpOutOfBounds {
                            from_pc: pj.fused_pc,
                            target_pc: new_target as isize,
                        },
                    )?;
                    if let SuperOp::IncLocalJumpBack(s, _) = fused_code[pj.fused_pc] {
                        fused_code[pj.fused_pc] = SuperOp::IncLocalJumpBack(s, dist as u32);
                    }
                }
                PendingJumpKind::SuperDecJumpBack => {
                    let dist = pj.fused_pc.checked_sub(new_target).ok_or(
                        SuperVmError::JumpOutOfBounds {
                            from_pc: pj.fused_pc,
                            target_pc: new_target as isize,
                        },
                    )?;
                    if let SuperOp::DecLocalJumpBack(s, _) = fused_code[pj.fused_pc] {
                        fused_code[pj.fused_pc] = SuperOp::DecLocalJumpBack(s, dist as u32);
                    }
                }
            }
        }

        let report = FusionReport {
            original_len: len,
            fused_len: fused_code.len(),
            super_ops_emitted,
            blocked_by_jump_target,
            pattern_counts,
        };

        Ok(FusedChunk {
            name: chunk.name.clone(),
            local_count: chunk.local_count,
            strings: chunk.strings.clone(),
            code: fused_code,
            fused_to_orig_pc,
            orig_to_fused_pc,
            report,
        })
    }
}

/// Runtime value operated on by `SuperVmExecutor`.
#[derive(Debug, Clone, PartialEq)]
pub enum VmValue {
    /// `undefined`
    Undefined,
    /// `null`
    Null,
    /// Boolean.
    Bool(bool),
    /// 64-bit signed integer.
    Int(i64),
    /// IEEE-754 floating-point number.
    Float(f64),
    /// Heap-allocated string.
    Str(String),
    /// Handle to an object stored in `VmHeap`.
    Object(u32),
    /// Handle to an array stored in `VmHeap`.
    Array(u32),
    /// Handle to a registered native host function.
    NativeFn(u32),
}

impl VmValue {
    /// ECMAScript `ToBoolean` coercion.
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(i) => *i != 0,
            Self::Float(f) => *f != 0.0 && !f.is_nan(),
            Self::Str(s) => !s.is_empty(),
            Self::Object(_) | Self::Array(_) | Self::NativeFn(_) => true,
        }
    }

    /// Converts numeric values to `f64` when mixed-mode arithmetic is required.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            Self::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    /// Bit-exact equality check (treating `NaN == NaN` for deterministic test
    /// equivalence comparison).
    pub fn bit_exact_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Undefined, Self::Undefined) | (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Object(a), Self::Object(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::NativeFn(a), Self::NativeFn(b)) => a == b,
            _ => false,
        }
    }
}

/// Native host function signature for `SuperVmExecutor`.
pub type NativeHostFn = fn(&[VmValue]) -> Result<VmValue, SuperVmError>;

/// Heap storage for objects and arrays created during VM execution.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VmHeap {
    /// Objects indexed by handle.
    pub objects: Vec<BTreeMap<String, VmValue>>,
    /// Arrays indexed by handle.
    pub arrays: Vec<Vec<VmValue>>,
}

impl VmHeap {
    /// Allocates a new empty object and returns its handle.
    pub fn alloc_object(&mut self) -> u32 {
        let id = self.objects.len() as u32;
        self.objects.push(BTreeMap::new());
        id
    }

    /// Allocates a new array with initial elements and returns its handle.
    pub fn alloc_array(&mut self, elements: Vec<VmValue>) -> u32 {
        let id = self.arrays.len() as u32;
        self.arrays.push(elements);
        id
    }

    /// Sets a property on an existing object handle.
    pub fn set_prop(&mut self, handle: u32, key: impl Into<String>, value: VmValue) -> Result<(), SuperVmError> {
        let obj = self
            .objects
            .get_mut(handle as usize)
            .ok_or_else(|| SuperVmError::NotAnObject(format!("Object({})", handle)))?;
        obj.insert(key.into(), value);
        Ok(())
    }

    /// Gets a property on an existing object handle.
    pub fn get_prop(&self, handle: u32, key: &str) -> Result<VmValue, SuperVmError> {
        let obj = self
            .objects
            .get(handle as usize)
            .ok_or_else(|| SuperVmError::NotAnObject(format!("Object({})", handle)))?;
        Ok(obj.get(key).cloned().unwrap_or(VmValue::Undefined))
    }
}

/// Execution result returned by `SuperVmExecutor::execute_unfused` and
/// `SuperVmExecutor::execute_fused`.
#[derive(Debug, Clone)]
pub struct ExecResult {
    /// Return value of the chunk.
    pub return_value: VmValue,
    /// Snapshot of all local variable slots at exit.
    pub locals: Vec<VmValue>,
    /// Final heap state at exit.
    pub heap: VmHeap,
    /// Total dispatch steps executed.
    pub steps: u64,
    /// Count of fused superinstruction dispatches executed.
    pub super_steps: u64,
}

/// Dual-mode bytecode VM capable of executing both unfused `BytecodeChunk` and
/// fused `FusedChunk` with identical semantics.
pub struct SuperVmExecutor {
    step_limit: u64,
    natives: BTreeMap<u32, NativeHostFn>,
}

impl Default for SuperVmExecutor {
    fn default() -> Self {
        Self::new(10_000_000)
    }
}

impl SuperVmExecutor {
    /// Creates a new `SuperVmExecutor` with the specified step/gas limit.
    pub fn new(step_limit: u64) -> Self {
        Self {
            step_limit,
            natives: BTreeMap::new(),
        }
    }

    /// Registers a native host function under `id`.
    pub fn register_native(&mut self, id: u32, func: NativeHostFn) {
        self.natives.insert(id, func);
    }

    /// Executes an unfused `BytecodeChunk` with optional initial locals and heap.
    pub fn execute_unfused(
        &self,
        chunk: &BytecodeChunk,
        initial_locals: &[VmValue],
        initial_heap: VmHeap,
    ) -> Result<ExecResult, SuperVmError> {
        chunk.validate()?;
        let mut locals = vec![VmValue::Undefined; chunk.local_count as usize];
        for (i, v) in initial_locals.iter().enumerate() {
            if i < locals.len() {
                locals[i] = v.clone();
            }
        }
        let mut stack: Vec<VmValue> = Vec::with_capacity(64);
        let mut heap = initial_heap;
        let mut pc = 0usize;
        let mut steps = 0u64;

        while pc < chunk.code.len() {
            steps = steps.saturating_add(1);
            if steps > self.step_limit {
                return Err(SuperVmError::StepLimitExceeded(self.step_limit));
            }
            let op = &chunk.code[pc];
            match self.exec_base_op(op, pc, &chunk.strings, &mut locals, &mut stack, &mut heap)? {
                StepControl::Next => pc += 1,
                StepControl::JumpTo(target) => pc = target,
                StepControl::Return(val) => {
                    return Ok(ExecResult {
                        return_value: val,
                        locals,
                        heap,
                        steps,
                        super_steps: 0,
                    });
                }
            }
        }

        let ret = stack.pop().unwrap_or(VmValue::Undefined);
        Ok(ExecResult {
            return_value: ret,
            locals,
            heap,
            steps,
            super_steps: 0,
        })
    }

    /// Executes a fused `FusedChunk` with optional initial locals and heap.
    pub fn execute_fused(
        &self,
        chunk: &FusedChunk,
        initial_locals: &[VmValue],
        initial_heap: VmHeap,
    ) -> Result<ExecResult, SuperVmError> {
        let mut locals = vec![VmValue::Undefined; chunk.local_count as usize];
        for (i, v) in initial_locals.iter().enumerate() {
            if i < locals.len() {
                locals[i] = v.clone();
            }
        }
        let mut stack: Vec<VmValue> = Vec::with_capacity(64);
        let mut heap = initial_heap;
        let mut pc = 0usize;
        let mut steps = 0u64;
        let mut super_steps = 0u64;

        while pc < chunk.code.len() {
            steps = steps.saturating_add(1);
            if steps > self.step_limit {
                return Err(SuperVmError::StepLimitExceeded(self.step_limit));
            }
            let op = &chunk.code[pc];
            if op.is_super() {
                super_steps = super_steps.saturating_add(1);
            }
            match op {
                SuperOp::Base(base) => {
                    match self.exec_base_op(
                        base,
                        pc,
                        &chunk.strings,
                        &mut locals,
                        &mut stack,
                        &mut heap,
                    )? {
                        StepControl::Next => pc += 1,
                        StepControl::JumpTo(target) => pc = target,
                        StepControl::Return(val) => {
                            return Ok(ExecResult {
                                return_value: val,
                                locals,
                                heap,
                                steps,
                                super_steps,
                            });
                        }
                    }
                }
                SuperOp::LoadLocalLoadLocalAdd(a, b) => {
                    let va = locals[*a as usize].clone();
                    let vb = locals[*b as usize].clone();
                    stack.push(Self::vm_add(va, vb));
                    pc += 1;
                }
                SuperOp::LoadLocalLoadLocalSub(a, b) => {
                    let va = locals[*a as usize].clone();
                    let vb = locals[*b as usize].clone();
                    stack.push(Self::vm_sub(va, vb));
                    pc += 1;
                }
                SuperOp::LoadLocalLoadLocalMul(a, b) => {
                    let va = locals[*a as usize].clone();
                    let vb = locals[*b as usize].clone();
                    stack.push(Self::vm_mul(va, vb));
                    pc += 1;
                }
                SuperOp::LoadLocalConstIntAdd(slot, imm) => {
                    let va = locals[*slot as usize].clone();
                    stack.push(Self::vm_add(va, VmValue::Int(*imm)));
                    pc += 1;
                }
                SuperOp::LoadLocalConstIntSub(slot, imm) => {
                    let va = locals[*slot as usize].clone();
                    stack.push(Self::vm_sub(va, VmValue::Int(*imm)));
                    pc += 1;
                }
                SuperOp::LoadLocalConstIntCmpLtJumpIfFalse(slot, imm, rel) => {
                    let cond = Self::vm_cmp_lt(&locals[*slot as usize], &VmValue::Int(*imm));
                    if !cond {
                        pc = Self::apply_rel_jump(pc, *rel)?;
                    } else {
                        pc += 1;
                    }
                }
                SuperOp::LoadLocalConstIntCmpLeJumpIfFalse(slot, imm, rel) => {
                    let cond = Self::vm_cmp_le(&locals[*slot as usize], &VmValue::Int(*imm));
                    if !cond {
                        pc = Self::apply_rel_jump(pc, *rel)?;
                    } else {
                        pc += 1;
                    }
                }
                SuperOp::LoadLocalLoadLocalCmpLtJumpIfFalse(a, b, rel) => {
                    let cond = Self::vm_cmp_lt(&locals[*a as usize], &locals[*b as usize]);
                    if !cond {
                        pc = Self::apply_rel_jump(pc, *rel)?;
                    } else {
                        pc += 1;
                    }
                }
                SuperOp::LoadLocalLoadLocalCmpGeJumpIfFalse(a, b, rel) => {
                    let cond = Self::vm_cmp_ge(&locals[*a as usize], &locals[*b as usize]);
                    if !cond {
                        pc = Self::apply_rel_jump(pc, *rel)?;
                    } else {
                        pc += 1;
                    }
                }
                SuperOp::GetPropCall(prop_idx, argc) => {
                    let prop_name = chunk
                        .strings
                        .get(*prop_idx as usize)
                        .ok_or(SuperVmError::InvalidStringIndex(*prop_idx))?;
                    let argc_usize = *argc as usize;
                    if stack.len() < argc_usize + 1 {
                        return Err(SuperVmError::StackUnderflow { pc });
                    }
                    let split_at = stack.len() - argc_usize;
                    let args: Vec<VmValue> = stack.drain(split_at..).collect();
                    let recv = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                    let callee = match recv {
                        VmValue::Object(h) => heap.get_prop(h, prop_name)?,
                        other => return Err(SuperVmError::NotAnObject(format!("{:?}", other))),
                    };
                    let res = self.invoke_callee(callee, &args)?;
                    stack.push(res);
                    pc += 1;
                }
                SuperOp::LoadLocalGetPropCall(slot, prop_idx, argc) => {
                    let prop_name = chunk
                        .strings
                        .get(*prop_idx as usize)
                        .ok_or(SuperVmError::InvalidStringIndex(*prop_idx))?;
                    let argc_usize = *argc as usize;
                    if stack.len() < argc_usize {
                        return Err(SuperVmError::StackUnderflow { pc });
                    }
                    let split_at = stack.len() - argc_usize;
                    let args: Vec<VmValue> = stack.drain(split_at..).collect();
                    let recv = locals[*slot as usize].clone();
                    let callee = match recv {
                        VmValue::Object(h) => heap.get_prop(h, prop_name)?,
                        other => return Err(SuperVmError::NotAnObject(format!("{:?}", other))),
                    };
                    let res = self.invoke_callee(callee, &args)?;
                    stack.push(res);
                    pc += 1;
                }
                SuperOp::IncLocalJumpBack(slot, dist) => {
                    Self::inc_local_slot(&mut locals[*slot as usize]);
                    pc = pc.checked_sub(*dist as usize).ok_or(
                        SuperVmError::JumpOutOfBounds {
                            from_pc: pc,
                            target_pc: (pc as isize) - (*dist as isize),
                        },
                    )?;
                }
                SuperOp::DecLocalJumpBack(slot, dist) => {
                    Self::dec_local_slot(&mut locals[*slot as usize]);
                    pc = pc.checked_sub(*dist as usize).ok_or(
                        SuperVmError::JumpOutOfBounds {
                            from_pc: pc,
                            target_pc: (pc as isize) - (*dist as isize),
                        },
                    )?;
                }
                SuperOp::LoadLocalStoreLocal(src, dst) => {
                    locals[*dst as usize] = locals[*src as usize].clone();
                    pc += 1;
                }
                SuperOp::ConstIntStoreLocal(imm, dst) => {
                    locals[*dst as usize] = VmValue::Int(*imm);
                    pc += 1;
                }
                SuperOp::AddStoreLocal(dst) => {
                    let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                    let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                    locals[*dst as usize] = Self::vm_add(a, b);
                    pc += 1;
                }
                SuperOp::LoadLocalIncStoreLocal(slot) => {
                    let cur = locals[*slot as usize].clone();
                    locals[*slot as usize] = Self::vm_add(cur, VmValue::Int(1));
                    pc += 1;
                }
                SuperOp::LoadLocalLoadLocalGetElem(arr_slot, idx_slot) => {
                    let arr_val = &locals[*arr_slot as usize];
                    let idx_val = &locals[*idx_slot as usize];
                    let elem = Self::vm_get_elem(arr_val, idx_val, &heap)?;
                    stack.push(elem);
                    pc += 1;
                }
            }
        }

        let ret = stack.pop().unwrap_or(VmValue::Undefined);
        Ok(ExecResult {
            return_value: ret,
            locals,
            heap,
            steps,
            super_steps,
        })
    }

    /// Runs `chunk` both unfused and fused (via `fuser`) and asserts bit-exact
    /// equivalence of return value, all local slots, and heap contents.
    pub fn verify_equivalence(
        &self,
        fuser: &SuperinstructionFuser,
        chunk: &BytecodeChunk,
        initial_locals: &[VmValue],
        initial_heap: VmHeap,
    ) -> Result<(ExecResult, ExecResult, FusedChunk), SuperVmError> {
        let fused = fuser.fuse(chunk)?;
        let unfused_res = self.execute_unfused(chunk, initial_locals, initial_heap.clone())?;
        let fused_res = self.execute_fused(&fused, initial_locals, initial_heap)?;

        if !unfused_res.return_value.bit_exact_eq(&fused_res.return_value) {
            return Err(SuperVmError::EquivalenceMismatch {
                detail: format!(
                    "return value mismatch: unfused={:?}, fused={:?}",
                    unfused_res.return_value, fused_res.return_value
                ),
            });
        }
        if unfused_res.locals.len() != fused_res.locals.len()
            || !unfused_res
                .locals
                .iter()
                .zip(fused_res.locals.iter())
                .all(|(a, b)| a.bit_exact_eq(b))
        {
            return Err(SuperVmError::EquivalenceMismatch {
                detail: format!(
                    "locals mismatch: unfused={:?}, fused={:?}",
                    unfused_res.locals, fused_res.locals
                ),
            });
        }
        if unfused_res.heap != fused_res.heap {
            return Err(SuperVmError::EquivalenceMismatch {
                detail: "heap state diverged between unfused and fused execution".to_string(),
            });
        }
        Ok((unfused_res, fused_res, fused))
    }

    fn exec_base_op(
        &self,
        op: &BaseOp,
        pc: usize,
        strings: &[String],
        locals: &mut [VmValue],
        stack: &mut Vec<VmValue>,
        heap: &mut VmHeap,
    ) -> Result<StepControl, SuperVmError> {
        match *op {
            BaseOp::Nop => {}
            BaseOp::ConstInt(i) => stack.push(VmValue::Int(i)),
            BaseOp::ConstFloat(f) => stack.push(VmValue::Float(f)),
            BaseOp::ConstBool(b) => stack.push(VmValue::Bool(b)),
            BaseOp::ConstNull => stack.push(VmValue::Null),
            BaseOp::ConstUndefined => stack.push(VmValue::Undefined),
            BaseOp::ConstStr(idx) => {
                let s = strings
                    .get(idx as usize)
                    .ok_or(SuperVmError::InvalidStringIndex(idx))?;
                stack.push(VmValue::Str(s.clone()));
            }
            BaseOp::LoadLocal(slot) => {
                let v = locals
                    .get(slot as usize)
                    .ok_or(SuperVmError::InvalidLocalSlot {
                        slot,
                        local_count: locals.len() as u16,
                    })?
                    .clone();
                stack.push(v);
            }
            BaseOp::StoreLocal(slot) => {
                let v = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let local_count = locals.len() as u16;
                let dst = locals
                    .get_mut(slot as usize)
                    .ok_or(SuperVmError::InvalidLocalSlot { slot, local_count })?;
                *dst = v;
            }
            BaseOp::Dup => {
                let top = stack
                    .last()
                    .ok_or(SuperVmError::StackUnderflow { pc })?
                    .clone();
                stack.push(top);
            }
            BaseOp::Pop => {
                stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
            }
            BaseOp::Swap => {
                let len = stack.len();
                if len < 2 {
                    return Err(SuperVmError::StackUnderflow { pc });
                }
                stack.swap(len - 1, len - 2);
            }
            BaseOp::Add => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(Self::vm_add(a, b));
            }
            BaseOp::Sub => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(Self::vm_sub(a, b));
            }
            BaseOp::Mul => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(Self::vm_mul(a, b));
            }
            BaseOp::Div => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let res = match (a, b) {
                    (VmValue::Int(_), VmValue::Int(0)) => return Err(SuperVmError::DivisionByZero),
                    (VmValue::Int(x), VmValue::Int(y)) => VmValue::Int(x.wrapping_div(y)),
                    (x, y) => VmValue::Float(
                        x.as_f64().unwrap_or(f64::NAN) / y.as_f64().unwrap_or(f64::NAN),
                    ),
                };
                stack.push(res);
            }
            BaseOp::Mod => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let res = match (a, b) {
                    (VmValue::Int(_), VmValue::Int(0)) => return Err(SuperVmError::DivisionByZero),
                    (VmValue::Int(x), VmValue::Int(y)) => VmValue::Int(x.wrapping_rem(y)),
                    (x, y) => VmValue::Float(
                        x.as_f64().unwrap_or(f64::NAN) % y.as_f64().unwrap_or(f64::NAN),
                    ),
                };
                stack.push(res);
            }
            BaseOp::Neg => {
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let res = match a {
                    VmValue::Int(x) => VmValue::Int(x.wrapping_neg()),
                    VmValue::Float(x) => VmValue::Float(-x),
                    other => VmValue::Float(-other.as_f64().unwrap_or(f64::NAN)),
                };
                stack.push(res);
            }
            BaseOp::BitAnd => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let ai = Self::to_i32(&a);
                let bi = Self::to_i32(&b);
                stack.push(VmValue::Int((ai & bi) as i64));
            }
            BaseOp::BitOr => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let ai = Self::to_i32(&a);
                let bi = Self::to_i32(&b);
                stack.push(VmValue::Int((ai | bi) as i64));
            }
            BaseOp::BitXor => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let ai = Self::to_i32(&a);
                let bi = Self::to_i32(&b);
                stack.push(VmValue::Int((ai ^ bi) as i64));
            }
            BaseOp::CmpEq => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(VmValue::Bool(a == b));
            }
            BaseOp::CmpNe => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(VmValue::Bool(a != b));
            }
            BaseOp::CmpLt => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(VmValue::Bool(Self::vm_cmp_lt(&a, &b)));
            }
            BaseOp::CmpLe => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(VmValue::Bool(Self::vm_cmp_le(&a, &b)));
            }
            BaseOp::CmpGt => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(VmValue::Bool(Self::vm_cmp_lt(&b, &a)));
            }
            BaseOp::CmpGe => {
                let b = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let a = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                stack.push(VmValue::Bool(Self::vm_cmp_ge(&a, &b)));
            }
            BaseOp::Jump(rel) => {
                return Ok(StepControl::JumpTo(Self::apply_rel_jump(pc, rel)?));
            }
            BaseOp::JumpIfFalse(rel) => {
                let cond = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                if !cond.is_truthy() {
                    return Ok(StepControl::JumpTo(Self::apply_rel_jump(pc, rel)?));
                }
            }
            BaseOp::JumpIfTrue(rel) => {
                let cond = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                if cond.is_truthy() {
                    return Ok(StepControl::JumpTo(Self::apply_rel_jump(pc, rel)?));
                }
            }
            BaseOp::JumpBack(dist) => {
                let target = pc.checked_sub(dist as usize).ok_or(
                    SuperVmError::JumpOutOfBounds {
                        from_pc: pc,
                        target_pc: (pc as isize) - (dist as isize),
                    },
                )?;
                return Ok(StepControl::JumpTo(target));
            }
            BaseOp::IncLocal(slot) => {
                Self::inc_local_slot(&mut locals[slot as usize]);
            }
            BaseOp::DecLocal(slot) => {
                Self::dec_local_slot(&mut locals[slot as usize]);
            }
            BaseOp::GetProp(idx) => {
                let prop_name = strings
                    .get(idx as usize)
                    .ok_or(SuperVmError::InvalidStringIndex(idx))?;
                let recv = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let val = match recv {
                    VmValue::Object(h) => heap.get_prop(h, prop_name)?,
                    other => return Err(SuperVmError::NotAnObject(format!("{:?}", other))),
                };
                stack.push(val);
            }
            BaseOp::SetProp(idx) => {
                let prop_name = strings
                    .get(idx as usize)
                    .ok_or(SuperVmError::InvalidStringIndex(idx))?;
                let val = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let recv = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                match recv {
                    VmValue::Object(h) => heap.set_prop(h, prop_name.clone(), val.clone())?,
                    other => return Err(SuperVmError::NotAnObject(format!("{:?}", other))),
                }
                stack.push(val);
            }
            BaseOp::GetElem => {
                let idx = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let arr = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let elem = Self::vm_get_elem(&arr, &idx, heap)?;
                stack.push(elem);
            }
            BaseOp::SetElem => {
                let val = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let idx = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let arr = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                match (arr, idx) {
                    (VmValue::Array(h), VmValue::Int(i)) if i >= 0 => {
                        let a = heap
                            .arrays
                            .get_mut(h as usize)
                            .ok_or_else(|| SuperVmError::NotAnArray(format!("Array({})", h)))?;
                        let iu = i as usize;
                        if iu >= a.len() {
                            a.resize(iu + 1, VmValue::Undefined);
                        }
                        a[iu] = val.clone();
                    }
                    (other, _) => return Err(SuperVmError::NotAnArray(format!("{:?}", other))),
                }
                stack.push(val);
            }
            BaseOp::Call(argc) => {
                let argc_usize = argc as usize;
                if stack.len() < argc_usize + 1 {
                    return Err(SuperVmError::StackUnderflow { pc });
                }
                let split_at = stack.len() - argc_usize;
                let args: Vec<VmValue> = stack.drain(split_at..).collect();
                let callee = stack.pop().ok_or(SuperVmError::StackUnderflow { pc })?;
                let res = self.invoke_callee(callee, &args)?;
                stack.push(res);
            }
            BaseOp::NewObject => {
                let h = heap.alloc_object();
                stack.push(VmValue::Object(h));
            }
            BaseOp::NewArray(count) => {
                let count_usize = count as usize;
                if stack.len() < count_usize {
                    return Err(SuperVmError::StackUnderflow { pc });
                }
                let split_at = stack.len() - count_usize;
                let elems: Vec<VmValue> = stack.drain(split_at..).collect();
                let h = heap.alloc_array(elems);
                stack.push(VmValue::Array(h));
            }
            BaseOp::Return => {
                let val = stack.pop().unwrap_or(VmValue::Undefined);
                return Ok(StepControl::Return(val));
            }
            BaseOp::Halt => {
                let val = stack.pop().unwrap_or(VmValue::Undefined);
                return Ok(StepControl::Return(val));
            }
        }
        Ok(StepControl::Next)
    }

    fn invoke_callee(&self, callee: VmValue, args: &[VmValue]) -> Result<VmValue, SuperVmError> {
        match callee {
            VmValue::NativeFn(id) => {
                let func = self
                    .natives
                    .get(&id)
                    .ok_or(SuperVmError::UnknownNativeFn(id))?;
                func(args)
            }
            other => Err(SuperVmError::NotCallable(format!("{:?}", other))),
        }
    }

    fn apply_rel_jump(pc: usize, rel: i32) -> Result<usize, SuperVmError> {
        let target = (pc as isize) + 1 + (rel as isize);
        if target < 0 {
            Err(SuperVmError::JumpOutOfBounds {
                from_pc: pc,
                target_pc: target,
            })
        } else {
            Ok(target as usize)
        }
    }

    fn vm_add(a: VmValue, b: VmValue) -> VmValue {
        match (a, b) {
            (VmValue::Int(x), VmValue::Int(y)) => VmValue::Int(x.wrapping_add(y)),
            (VmValue::Str(mut s), VmValue::Str(t)) => {
                s.push_str(&t);
                VmValue::Str(s)
            }
            (x, y) => {
                VmValue::Float(x.as_f64().unwrap_or(f64::NAN) + y.as_f64().unwrap_or(f64::NAN))
            }
        }
    }

    fn vm_sub(a: VmValue, b: VmValue) -> VmValue {
        match (a, b) {
            (VmValue::Int(x), VmValue::Int(y)) => VmValue::Int(x.wrapping_sub(y)),
            (x, y) => {
                VmValue::Float(x.as_f64().unwrap_or(f64::NAN) - y.as_f64().unwrap_or(f64::NAN))
            }
        }
    }

    fn vm_mul(a: VmValue, b: VmValue) -> VmValue {
        match (a, b) {
            (VmValue::Int(x), VmValue::Int(y)) => VmValue::Int(x.wrapping_mul(y)),
            (x, y) => {
                VmValue::Float(x.as_f64().unwrap_or(f64::NAN) * y.as_f64().unwrap_or(f64::NAN))
            }
        }
    }

    fn vm_cmp_lt(a: &VmValue, b: &VmValue) -> bool {
        match (a, b) {
            (VmValue::Int(x), VmValue::Int(y)) => x < y,
            (VmValue::Str(x), VmValue::Str(y)) => x < y,
            (x, y) => x.as_f64().unwrap_or(f64::NAN) < y.as_f64().unwrap_or(f64::NAN),
        }
    }

    fn vm_cmp_le(a: &VmValue, b: &VmValue) -> bool {
        match (a, b) {
            (VmValue::Int(x), VmValue::Int(y)) => x <= y,
            (VmValue::Str(x), VmValue::Str(y)) => x <= y,
            (x, y) => x.as_f64().unwrap_or(f64::NAN) <= y.as_f64().unwrap_or(f64::NAN),
        }
    }

    fn vm_cmp_ge(a: &VmValue, b: &VmValue) -> bool {
        match (a, b) {
            (VmValue::Int(x), VmValue::Int(y)) => x >= y,
            (VmValue::Str(x), VmValue::Str(y)) => x >= y,
            (x, y) => x.as_f64().unwrap_or(f64::NAN) >= y.as_f64().unwrap_or(f64::NAN),
        }
    }

    fn inc_local_slot(slot: &mut VmValue) {
        match slot {
            VmValue::Int(i) => *i = i.wrapping_add(1),
            VmValue::Float(f) => *f += 1.0,
            other => *other = VmValue::Float(other.as_f64().unwrap_or(f64::NAN) + 1.0),
        }
    }

    fn dec_local_slot(slot: &mut VmValue) {
        match slot {
            VmValue::Int(i) => *i = i.wrapping_sub(1),
            VmValue::Float(f) => *f -= 1.0,
            other => *other = VmValue::Float(other.as_f64().unwrap_or(f64::NAN) - 1.0),
        }
    }

    fn to_i32(v: &VmValue) -> i32 {
        match v {
            VmValue::Int(i) => *i as i32,
            VmValue::Float(f) if f.is_finite() => *f as i64 as i32,
            VmValue::Bool(b) => i32::from(*b),
            _ => 0,
        }
    }

    fn vm_get_elem(arr: &VmValue, idx: &VmValue, heap: &VmHeap) -> Result<VmValue, SuperVmError> {
        match (arr, idx) {
            (VmValue::Array(h), VmValue::Int(i)) if *i >= 0 => {
                let a = heap
                    .arrays
                    .get(*h as usize)
                    .ok_or_else(|| SuperVmError::NotAnArray(format!("Array({})", h)))?;
                Ok(a.get(*i as usize).cloned().unwrap_or(VmValue::Undefined))
            }
            (VmValue::Array(_), _) => Ok(VmValue::Undefined),
            (other, _) => Err(SuperVmError::NotAnArray(format!("{:?}", other))),
        }
    }
}

enum StepControl {
    Next,
    JumpTo(usize),
    Return(VmValue),
}


// ============================================================================
// SECTION 3: ECMA-426 SourceMap v3 VLQ Codec & StackTrace Symbolicator
// ============================================================================

/// Errors produced by Base64-VLQ decoding, SourceMap v3 parsing, or symbolication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceMapError {
    /// Encountered a byte that is not a valid Base64 alphabet character.
    InvalidBase64Char(u8),
    /// VLQ stream ended mid-integer while continuation bit was still set.
    UnexpectedEndOfVlq,
    /// VLQ integer exceeded 64-bit magnitude bounds.
    VlqOverflow,
    /// Segment contained an invalid number of VLQ fields (valid: 1, 4, or 5).
    InvalidSegmentFieldCount(usize),
    /// Relative VLQ delta produced a negative absolute coordinate or index.
    NegativeCoordinate {
        /// Name of the coordinate field that underflowed.
        field: &'static str,
        /// Resulting negative value.
        value: i64,
    },
    /// Malformed JSON syntax at byte offset.
    JsonSyntax {
        /// Byte offset in the input string.
        offset: usize,
        /// Human-readable error detail.
        message: String,
    },
    /// Unsupported SourceMap version (ECMA-426 requires `version: 3`).
    UnsupportedVersion(u64),
    /// Required JSON field missing or wrong type.
    MissingOrInvalidField(&'static str),
    /// Mapping referenced an out-of-bounds source or name index.
    IndexOutOfBounds {
        /// `"sources"` or `"names"`.
        table: &'static str,
        /// Out-of-bounds index.
        index: usize,
        /// Table length.
        len: usize,
    },
}

impl fmt::Display for SourceMapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBase64Char(b) => write!(f, "invalid Base64-VLQ byte 0x{:02x}", b),
            Self::UnexpectedEndOfVlq => write!(f, "unexpected end of Base64-VLQ sequence"),
            Self::VlqOverflow => write!(f, "Base64-VLQ integer overflow"),
            Self::InvalidSegmentFieldCount(n) => {
                write!(f, "invalid SourceMap segment field count {} (expected 1, 4, or 5)", n)
            }
            Self::NegativeCoordinate { field, value } => {
                write!(f, "SourceMap {} became negative ({})", field, value)
            }
            Self::JsonSyntax { offset, message } => {
                write!(f, "SourceMap JSON syntax error at byte {}: {}", offset, message)
            }
            Self::UnsupportedVersion(v) => {
                write!(f, "unsupported SourceMap version {} (expected 3)", v)
            }
            Self::MissingOrInvalidField(field) => {
                write!(f, "SourceMap missing or invalid field '{}'", field)
            }
            Self::IndexOutOfBounds { table, index, len } => {
                write!(f, "SourceMap {} index {} out of bounds (len={})", table, index, len)
            }
        }
    }
}

impl std::error::Error for SourceMapError {}

/// Standard Base64 alphabet for ECMA-426 Base64-VLQ encoding.
const BASE64_ENCODE_TABLE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Lookup table mapping ASCII bytes to 6-bit Base64 values (`0xFF` = invalid).
const fn build_base64_decode_table() -> [u8; 256] {
    let mut table = [0xFFu8; 256];
    let mut i = 0usize;
    while i < 64 {
        table[BASE64_ENCODE_TABLE[i] as usize] = i as u8;
        i += 1;
    }
    table
}

const BASE64_DECODE_TABLE: [u8; 256] = build_base64_decode_table();
const VLQ_BASE_SHIFT: u32 = 5;
const VLQ_BASE: u64 = 1 << VLQ_BASE_SHIFT; // 32
const VLQ_BASE_MASK: u64 = VLQ_BASE - 1; // 0x1F
const VLQ_CONTINUATION_BIT: u64 = VLQ_BASE; // 0x20

/// ECMA-426 / SourceMap v3 Base64-VLQ encoder and decoder.
pub struct Base64Vlq;

impl Base64Vlq {
    /// Encodes a single signed 64-bit integer into Base64-VLQ and appends to `out`.
    pub fn encode_signed(value: i64, out: &mut String) {
        let mut vlq: u64 = if value < 0 {
            let mag = value.unsigned_abs();
            (mag << 1) | 1
        } else {
            (value as u64) << 1
        };

        loop {
            let mut digit = vlq & VLQ_BASE_MASK;
            vlq >>= VLQ_BASE_SHIFT;
            if vlq > 0 {
                digit |= VLQ_CONTINUATION_BIT;
            }
            out.push(BASE64_ENCODE_TABLE[digit as usize] as char);
            if vlq == 0 {
                break;
            }
        }
    }

    /// Encodes a slice of signed integers as a single Base64-VLQ segment string.
    pub fn encode_segment(values: &[i64]) -> String {
        let mut out = String::with_capacity(values.len() * 2);
        for &v in values {
            Self::encode_signed(v, &mut out);
        }
        out
    }

    /// Decodes a single signed 64-bit integer starting at `bytes[*cursor]`,
    /// advancing `*cursor` past the consumed Base64 characters.
    pub fn decode_signed(bytes: &[u8], cursor: &mut usize) -> Result<i64, SourceMapError> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;

        loop {
            if *cursor >= bytes.len() {
                return Err(SourceMapError::UnexpectedEndOfVlq);
            }
            let b = bytes[*cursor];
            *cursor += 1;
            let digit = BASE64_DECODE_TABLE[b as usize];
            if digit == 0xFF {
                return Err(SourceMapError::InvalidBase64Char(b));
            }
            let digit_u64 = u64::from(digit);
            let continuation = (digit_u64 & VLQ_CONTINUATION_BIT) != 0;
            let payload = digit_u64 & VLQ_BASE_MASK;

            if shift >= 64 {
                return Err(SourceMapError::VlqOverflow);
            }
            let shifted = payload
                .checked_shl(shift)
                .ok_or(SourceMapError::VlqOverflow)?;
            if (shifted >> shift) != payload {
                return Err(SourceMapError::VlqOverflow);
            }
            result |= shifted;
            shift += VLQ_BASE_SHIFT;

            if !continuation {
                break;
            }
        }

        let is_negative = (result & 1) == 1;
        let magnitude = result >> 1;
        if is_negative {
            if magnitude == (i64::MAX as u64) + 1 {
                Ok(i64::MIN)
            } else if magnitude <= i64::MAX as u64 {
                Ok(-(magnitude as i64))
            } else {
                Err(SourceMapError::VlqOverflow)
            }
        } else if magnitude <= i64::MAX as u64 {
            Ok(magnitude as i64)
        } else {
            Err(SourceMapError::VlqOverflow)
        }
    }

    /// Decodes an entire Base64-VLQ segment string into its vector of signed integers.
    pub fn decode_segment(segment: &str) -> Result<Vec<i64>, SourceMapError> {
        let bytes = segment.as_bytes();
        let mut cursor = 0usize;
        let mut out = Vec::with_capacity(5);
        while cursor < bytes.len() {
            out.push(Self::decode_signed(bytes, &mut cursor)?);
        }
        Ok(out)
    }
}

/// Decoded ECMA-426 SourceMap v3 mapping segment (all coordinates are 0-based).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MappingSegment {
    /// 0-based line number in generated code.
    pub gen_line: u32,
    /// 0-based column number in generated code.
    pub gen_col: u32,
    /// Optional 0-based index into `sources`.
    pub source_index: Option<u32>,
    /// Optional 0-based line number in original source.
    pub orig_line: Option<u32>,
    /// Optional 0-based column number in original source.
    pub orig_col: Option<u32>,
    /// Optional 0-based index into `names`.
    pub name_index: Option<u32>,
}

/// Bias direction when querying a generated column that falls between two
/// mapping segments on the same line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupBias {
    /// Greatest segment whose `gen_col <= query_col` (ECMA-426 default).
    GreatestLowerBound,
    /// Least segment whose `gen_col >= query_col`.
    LeastUpperBound,
}

/// Resolved original source location returned by `SourceMapV3::original_position_for`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginalLocation {
    /// Resolved source URL/path (with `source_root` prepended if configured).
    pub source: String,
    /// 0-based original line number.
    pub orig_line: u32,
    /// 0-based original column number.
    pub orig_col: u32,
    /// Optional original identifier name.
    pub name: Option<String>,
    /// Whether this source is listed in `ignoreList`.
    pub ignored: bool,
    /// Optional line of original source text extracted from `sourcesContent`.
    pub source_line_text: Option<String>,
}

/// Full ECMA-426 SourceMap v3 representation with pre-indexed line tables for
/// `O(log N)` binary-search symbolication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMapV3 {
    /// Must be `3` per ECMA-426.
    pub version: u32,
    /// Optional generated filename.
    pub file: Option<String>,
    /// Optional URL/path prefix for entries in `sources`.
    pub source_root: Option<String>,
    /// List of original source filenames/URLs.
    pub sources: Vec<String>,
    /// Optional inline original source contents parallel to `sources`.
    pub sources_content: Vec<Option<String>>,
    /// List of symbol names referenced by 5-field segments.
    pub names: Vec<String>,
    /// Raw Base64-VLQ mappings string.
    pub mappings: String,
    /// ECMA-426 `ignoreList` (indices into `sources` representing third-party code).
    pub ignore_list: Vec<u32>,
    /// Line-indexed sorted mapping segments (`lines[gen_line]` sorted by `gen_col`).
    lines: Vec<Vec<MappingSegment>>,
}

impl SourceMapV3 {
    /// Parses a SourceMap v3 JSON document and decodes its Base64-VLQ mappings.
    pub fn from_json(json: &str) -> Result<Self, SourceMapError> {
        let mut parser = MiniJsonParser::new(json);
        let root = parser.parse_value()?;
        parser.expect_eof()?;

        let obj = match root {
            MiniJson::Object(map) => map,
            _ => return Err(SourceMapError::MissingOrInvalidField("root object")),
        };

        let version = match obj.get("version") {
            Some(MiniJson::Number(n)) if *n == 3.0 => 3u32,
            Some(MiniJson::Number(n)) => return Err(SourceMapError::UnsupportedVersion(*n as u64)),
            _ => return Err(SourceMapError::MissingOrInvalidField("version")),
        };

        let file = match obj.get("file") {
            None | Some(MiniJson::Null) => None,
            Some(MiniJson::String(s)) => Some(s.clone()),
            _ => return Err(SourceMapError::MissingOrInvalidField("file")),
        };

        let source_root = match obj.get("sourceRoot") {
            None | Some(MiniJson::Null) => None,
            Some(MiniJson::String(s)) => Some(s.clone()),
            _ => return Err(SourceMapError::MissingOrInvalidField("sourceRoot")),
        };

        let sources = match obj.get("sources") {
            Some(MiniJson::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    match item {
                        MiniJson::String(s) => out.push(s.clone()),
                        MiniJson::Null => out.push(String::new()),
                        _ => return Err(SourceMapError::MissingOrInvalidField("sources")),
                    }
                }
                out
            }
            _ => return Err(SourceMapError::MissingOrInvalidField("sources")),
        };

        let sources_content = match obj.get("sourcesContent") {
            None | Some(MiniJson::Null) => Vec::new(),
            Some(MiniJson::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    match item {
                        MiniJson::String(s) => out.push(Some(s.clone())),
                        MiniJson::Null => out.push(None),
                        _ => return Err(SourceMapError::MissingOrInvalidField("sourcesContent")),
                    }
                }
                out
            }
            _ => return Err(SourceMapError::MissingOrInvalidField("sourcesContent")),
        };

        let names = match obj.get("names") {
            None | Some(MiniJson::Null) => Vec::new(),
            Some(MiniJson::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    match item {
                        MiniJson::String(s) => out.push(s.clone()),
                        _ => return Err(SourceMapError::MissingOrInvalidField("names")),
                    }
                }
                out
            }
            _ => return Err(SourceMapError::MissingOrInvalidField("names")),
        };

        let mappings = match obj.get("mappings") {
            Some(MiniJson::String(s)) => s.clone(),
            _ => return Err(SourceMapError::MissingOrInvalidField("mappings")),
        };

        let ignore_list = match obj.get("ignoreList") {
            None | Some(MiniJson::Null) => Vec::new(),
            Some(MiniJson::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    match item {
                        MiniJson::Number(n) if *n >= 0.0 && n.fract() == 0.0 => {
                            out.push(*n as u32);
                        }
                        _ => return Err(SourceMapError::MissingOrInvalidField("ignoreList")),
                    }
                }
                out
            }
            _ => return Err(SourceMapError::MissingOrInvalidField("ignoreList")),
        };

        let lines = Self::decode_mappings(&mappings, sources.len(), names.len())?;

        Ok(Self {
            version,
            file,
            source_root,
            sources,
            sources_content,
            names,
            mappings,
            ignore_list,
            lines,
        })
    }

    /// Serializes this `SourceMapV3` into a valid ECMA-426 JSON string.
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(256 + self.mappings.len());
        out.push('{');
        let _ = write!(out, "\"version\":{}", self.version);
        if let Some(ref f) = self.file {
            out.push_str(",\"file\":");
            write_json_string(f, &mut out);
        }
        if let Some(ref root) = self.source_root {
            out.push_str(",\"sourceRoot\":");
            write_json_string(root, &mut out);
        }
        out.push_str(",\"sources\":[");
        for (i, s) in self.sources.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(s, &mut out);
        }
        out.push(']');
        if !self.sources_content.is_empty() {
            out.push_str(",\"sourcesContent\":[");
            for (i, c) in self.sources_content.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match c {
                    Some(text) => write_json_string(text, &mut out),
                    None => out.push_str("null"),
                }
            }
            out.push(']');
        }
        out.push_str(",\"names\":[");
        for (i, n) in self.names.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_json_string(n, &mut out);
        }
        out.push(']');
        out.push_str(",\"mappings\":");
        write_json_string(&self.mappings, &mut out);
        if !self.ignore_list.is_empty() {
            out.push_str(",\"ignoreList\":[");
            for (i, idx) in self.ignore_list.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{}", idx);
            }
            out.push(']');
        }
        out.push('}');
        out
    }

    /// Decodes a Base64-VLQ `mappings` string into line-indexed sorted segments.
    pub fn decode_mappings(
        mappings: &str,
        sources_len: usize,
        names_len: usize,
    ) -> Result<Vec<Vec<MappingSegment>>, SourceMapError> {
        let mut lines: Vec<Vec<MappingSegment>> = Vec::new();
        let mut prev_source: i64 = 0;
        let mut prev_orig_line: i64 = 0;
        let mut prev_orig_col: i64 = 0;
        let mut prev_name: i64 = 0;

        for (gen_line_idx, line_str) in mappings.split(';').enumerate() {
            let mut prev_gen_col: i64 = 0;
            let mut segs: Vec<MappingSegment> = Vec::new();
            if !line_str.is_empty() {
                for raw_seg in line_str.split(',') {
                    if raw_seg.is_empty() {
                        continue;
                    }
                    let fields = Base64Vlq::decode_segment(raw_seg)?;
                    match fields.len() {
                        1 => {
                            prev_gen_col += fields[0];
                            if prev_gen_col < 0 {
                                return Err(SourceMapError::NegativeCoordinate {
                                    field: "gen_col",
                                    value: prev_gen_col,
                                });
                            }
                            segs.push(MappingSegment {
                                gen_line: gen_line_idx as u32,
                                gen_col: prev_gen_col as u32,
                                source_index: None,
                                orig_line: None,
                                orig_col: None,
                                name_index: None,
                            });
                        }
                        4 | 5 => {
                            prev_gen_col += fields[0];
                            prev_source += fields[1];
                            prev_orig_line += fields[2];
                            prev_orig_col += fields[3];

                            if prev_gen_col < 0 {
                                return Err(SourceMapError::NegativeCoordinate {
                                    field: "gen_col",
                                    value: prev_gen_col,
                                });
                            }
                            if prev_source < 0 {
                                return Err(SourceMapError::NegativeCoordinate {
                                    field: "source_index",
                                    value: prev_source,
                                });
                            }
                            if (prev_source as usize) >= sources_len {
                                return Err(SourceMapError::IndexOutOfBounds {
                                    table: "sources",
                                    index: prev_source as usize,
                                    len: sources_len,
                                });
                            }
                            if prev_orig_line < 0 {
                                return Err(SourceMapError::NegativeCoordinate {
                                    field: "orig_line",
                                    value: prev_orig_line,
                                });
                            }
                            if prev_orig_col < 0 {
                                return Err(SourceMapError::NegativeCoordinate {
                                    field: "orig_col",
                                    value: prev_orig_col,
                                });
                            }

                            let name_index = if fields.len() == 5 {
                                prev_name += fields[4];
                                if prev_name < 0 {
                                    return Err(SourceMapError::NegativeCoordinate {
                                        field: "name_index",
                                        value: prev_name,
                                    });
                                }
                                if (prev_name as usize) >= names_len {
                                    return Err(SourceMapError::IndexOutOfBounds {
                                        table: "names",
                                        index: prev_name as usize,
                                        len: names_len,
                                    });
                                }
                                Some(prev_name as u32)
                            } else {
                                None
                            };

                            segs.push(MappingSegment {
                                gen_line: gen_line_idx as u32,
                                gen_col: prev_gen_col as u32,
                                source_index: Some(prev_source as u32),
                                orig_line: Some(prev_orig_line as u32),
                                orig_col: Some(prev_orig_col as u32),
                                name_index,
                            });
                        }
                        n => return Err(SourceMapError::InvalidSegmentFieldCount(n)),
                    }
                }
            }
            segs.sort_by_key(|s| s.gen_col);
            lines.push(segs);
        }

        Ok(lines)
    }

    /// Encodes line-indexed segments into a canonical Base64-VLQ `mappings` string.
    pub fn encode_mappings(lines: &[Vec<MappingSegment>]) -> String {
        let mut out = String::new();
        let mut prev_source: i64 = 0;
        let mut prev_orig_line: i64 = 0;
        let mut prev_orig_col: i64 = 0;
        let mut prev_name: i64 = 0;

        for (line_idx, segs) in lines.iter().enumerate() {
            if line_idx > 0 {
                out.push(';');
            }
            let mut prev_gen_col: i64 = 0;
            for (seg_idx, seg) in segs.iter().enumerate() {
                if seg_idx > 0 {
                    out.push(',');
                }
                let gc = i64::from(seg.gen_col);
                Base64Vlq::encode_signed(gc - prev_gen_col, &mut out);
                prev_gen_col = gc;

                if let (Some(src), Some(ol), Some(oc)) =
                    (seg.source_index, seg.orig_line, seg.orig_col)
                {
                    let src_i = i64::from(src);
                    let ol_i = i64::from(ol);
                    let oc_i = i64::from(oc);
                    Base64Vlq::encode_signed(src_i - prev_source, &mut out);
                    Base64Vlq::encode_signed(ol_i - prev_orig_line, &mut out);
                    Base64Vlq::encode_signed(oc_i - prev_orig_col, &mut out);
                    prev_source = src_i;
                    prev_orig_line = ol_i;
                    prev_orig_col = oc_i;

                    if let Some(name) = seg.name_index {
                        let name_i = i64::from(name);
                        Base64Vlq::encode_signed(name_i - prev_name, &mut out);
                        prev_name = name_i;
                    }
                }
            }
        }
        out
    }

    /// Performs an `O(log N)` binary-search lookup mapping a 0-based generated
    /// `(gen_line, gen_col)` position to its `OriginalLocation`.
    pub fn original_position_for(
        &self,
        gen_line: u32,
        gen_col: u32,
        bias: LookupBias,
    ) -> Option<OriginalLocation> {
        let segs = self.lines.get(gen_line as usize)?;
        if segs.is_empty() {
            return None;
        }
        let idx = match segs.binary_search_by_key(&gen_col, |s| s.gen_col) {
            Ok(exact) => exact,
            Err(insert_pos) => match bias {
                LookupBias::GreatestLowerBound => insert_pos.checked_sub(1)?,
                LookupBias::LeastUpperBound => {
                    if insert_pos < segs.len() {
                        insert_pos
                    } else {
                        return None;
                    }
                }
            },
        };
        let seg = segs[idx];
        let src_idx = seg.source_index? as usize;
        let orig_line = seg.orig_line?;
        let orig_col = seg.orig_col?;
        let raw_source = self.sources.get(src_idx)?;
        let source = match &self.source_root {
            Some(root) if !root.is_empty() => format!("{}{}", root, raw_source),
            _ => raw_source.clone(),
        };
        let name = seg
            .name_index
            .and_then(|ni| self.names.get(ni as usize))
            .cloned();
        let ignored = self.ignore_list.contains(&(src_idx as u32));
        let source_line_text = self
            .sources_content
            .get(src_idx)
            .and_then(|opt| opt.as_deref())
            .and_then(|content| content.lines().nth(orig_line as usize))
            .map(ToString::to_string);

        Some(OriginalLocation {
            source,
            orig_line,
            orig_col,
            name,
            ignored,
            source_line_text,
        })
    }

    /// Reverse lookup: finds the first generated `(gen_line, gen_col)` mapped to
    /// `(source_name, orig_line, orig_col)` (using exact or nearest column on `orig_line`).
    pub fn generated_position_for(
        &self,
        source_name: &str,
        orig_line: u32,
        orig_col: u32,
    ) -> Option<(u32, u32)> {
        let target_src_idx = self.sources.iter().position(|s| s == source_name)? as u32;
        let mut best: Option<(u32, u32, u32)> = None; // (col_diff, gen_line, gen_col)
        for segs in &self.lines {
            for seg in segs {
                if seg.source_index == Some(target_src_idx)
                    && seg.orig_line == Some(orig_line)
                    && let Some(oc) = seg.orig_col
                {
                    let diff = oc.abs_diff(orig_col);
                    if best.is_none_or(|(b_diff, _, _)| diff < b_diff) {
                        best = Some((diff, seg.gen_line, seg.gen_col));
                        if diff == 0 {
                            return Some((seg.gen_line, seg.gen_col));
                        }
                    }
                }
            }
        }
        best.map(|(_, gl, gc)| (gl, gc))
    }

    /// Composes two source maps: `self` (mapping bundle C -> intermediate B)
    /// with `upstream` (mapping intermediate B -> original source A), producing
    /// a direct source map (bundle C -> original source A).
    pub fn compose(&self, upstream: &SourceMapV3) -> SourceMapV3 {
        let mut builder = SourceMapBuilder::new(self.file.clone());
        for segs in &self.lines {
            for seg in segs {
                if let (Some(ol), Some(oc)) = (seg.orig_line, seg.orig_col)
                    && let Some(orig) =
                        upstream.original_position_for(ol, oc, LookupBias::GreatestLowerBound)
                {
                    let src_idx = builder.add_source(&orig.source, None);
                    let name_idx = orig
                        .name
                        .as_deref()
                        .or_else(|| {
                            seg.name_index
                                .and_then(|ni| self.names.get(ni as usize))
                                .map(String::as_str)
                        })
                        .map(|n| builder.add_name(n));
                    builder.add_mapping(
                        seg.gen_line,
                        seg.gen_col,
                        Some(src_idx),
                        Some(orig.orig_line),
                        Some(orig.orig_col),
                        name_idx,
                    );
                }
            }
        }
        builder.build()
    }

    /// Returns total number of decoded mapping segments across all lines.
    pub fn segment_count(&self) -> usize {
        self.lines.iter().map(Vec::len).sum()
    }

    /// Returns all decoded segments on `gen_line`.
    pub fn line_segments(&self, gen_line: u32) -> &[MappingSegment] {
        self.lines
            .get(gen_line as usize)
            .map_or(&[], Vec::as_slice)
    }
}

/// Ergonomic builder for constructing valid ECMA-426 `SourceMapV3` documents.
#[derive(Debug, Clone)]
pub struct SourceMapBuilder {
    file: Option<String>,
    source_root: Option<String>,
    sources: Vec<String>,
    source_to_idx: HashMap<String, u32>,
    sources_content: Vec<Option<String>>,
    names: Vec<String>,
    name_to_idx: HashMap<String, u32>,
    ignore_list: BTreeSet<u32>,
    lines: Vec<Vec<MappingSegment>>,
}

impl SourceMapBuilder {
    /// Creates a new builder for a generated `file`.
    pub fn new(file: Option<String>) -> Self {
        Self {
            file,
            source_root: None,
            sources: Vec::new(),
            source_to_idx: HashMap::new(),
            sources_content: Vec::new(),
            names: Vec::new(),
            name_to_idx: HashMap::new(),
            ignore_list: BTreeSet::new(),
            lines: Vec::new(),
        }
    }

    /// Sets the optional `sourceRoot` prefix.
    pub fn set_source_root(&mut self, root: impl Into<String>) {
        self.source_root = Some(root.into());
    }

    /// Registers an original source file (with optional inline content) and
    /// returns its 0-based `source_index`.
    pub fn add_source(&mut self, source: &str, content: Option<String>) -> u32 {
        if let Some(&idx) = self.source_to_idx.get(source) {
            if content.is_some() && (idx as usize) < self.sources_content.len() {
                self.sources_content[idx as usize] = content;
            }
            return idx;
        }
        let idx = self.sources.len() as u32;
        self.sources.push(source.to_string());
        self.source_to_idx.insert(source.to_string(), idx);
        self.sources_content.push(content);
        idx
    }

    /// Marks `source_index` as ignored in the ECMA-426 `ignoreList`.
    pub fn add_to_ignore_list(&mut self, source_index: u32) {
        self.ignore_list.insert(source_index);
    }

    /// Registers a symbol name and returns its 0-based `name_index`.
    pub fn add_name(&mut self, name: &str) -> u32 {
        if let Some(&idx) = self.name_to_idx.get(name) {
            return idx;
        }
        let idx = self.names.len() as u32;
        self.names.push(name.to_string());
        self.name_to_idx.insert(name.to_string(), idx);
        idx
    }

    /// Adds a 0-based mapping segment.
    pub fn add_mapping(
        &mut self,
        gen_line: u32,
        gen_col: u32,
        source_index: Option<u32>,
        orig_line: Option<u32>,
        orig_col: Option<u32>,
        name_index: Option<u32>,
    ) {
        let line_usize = gen_line as usize;
        if self.lines.len() <= line_usize {
            self.lines.resize_with(line_usize + 1, Vec::new);
        }
        self.lines[line_usize].push(MappingSegment {
            gen_line,
            gen_col,
            source_index,
            orig_line,
            orig_col,
            name_index,
        });
    }

    /// Finalizes and encodes the `SourceMapV3`.
    pub fn build(mut self) -> SourceMapV3 {
        for segs in &mut self.lines {
            segs.sort_by_key(|s| s.gen_col);
        }
        let mappings = SourceMapV3::encode_mappings(&self.lines);
        let has_any_content = self.sources_content.iter().any(Option::is_some);
        SourceMapV3 {
            version: 3,
            file: self.file,
            source_root: self.source_root,
            sources: self.sources,
            sources_content: if has_any_content {
                self.sources_content
            } else {
                Vec::new()
            },
            names: self.names,
            mappings,
            ignore_list: self.ignore_list.into_iter().collect(),
            lines: self.lines,
        }
    }
}

/// Parsed JavaScript stack frame before symbolication (1-based line/column).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedStackFrame {
    /// Optional function name from the raw stack trace.
    pub function_name: Option<String>,
    /// Generated script URL or file path.
    pub file: String,
    /// 1-based generated line number.
    pub line: u32,
    /// 1-based generated column number.
    pub column: u32,
}

/// Symbolicated stack frame with original location metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolicatedFrame {
    /// Function name (prefers SourceMap `name`, falls back to raw frame name).
    pub function_name: Option<String>,
    /// Original source path if symbolicated, else generated file path.
    pub file: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based column number.
    pub column: u32,
    /// `true` if successfully mapped through a registered `SourceMapV3`.
    pub symbolicated: bool,
    /// `true` if the mapped source is in the SourceMap's `ignoreList`.
    pub ignored: bool,
    /// Original source line excerpt if `sourcesContent` was available.
    pub source_excerpt: Option<String>,
}

/// Registry of `SourceMapV3` maps that parses and rewrites JavaScript stack
/// traces (V8 / SpiderMonkey / priti12 formats) into original source locations.
#[derive(Debug, Clone, Default)]
pub struct StackFrameSymbolicator {
    maps: HashMap<String, SourceMapV3>,
}

impl StackFrameSymbolicator {
    /// Creates an empty symbolicator.
    pub fn new() -> Self {
        Self {
            maps: HashMap::new(),
        }
    }

    /// Registers a `SourceMapV3` for a generated script URL or filename.
    pub fn register_map(&mut self, generated_url: impl Into<String>, map: SourceMapV3) {
        self.maps.insert(generated_url.into(), map);
    }

    /// Parses a single JS stack trace line (supports V8 `at fn (file:line:col)`,
    /// V8 anonymous `at file:line:col`, and SpiderMonkey `fn@file:line:col`).
    pub fn parse_frame_line(line: &str) -> Option<ParsedStackFrame> {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("at ") {
            let rest = rest.trim();
            if let (Some(open), Some(close)) = (rest.rfind('('), rest.rfind(')'))
                && open < close
            {
                let fn_name = rest[..open].trim();
                let loc = &rest[open + 1..close];
                let (file, ln, col) = Self::split_file_line_col(loc)?;
                return Some(ParsedStackFrame {
                    function_name: if fn_name.is_empty() {
                        None
                    } else {
                        Some(fn_name.to_string())
                    },
                    file,
                    line: ln,
                    column: col,
                });
            }
            let (file, ln, col) = Self::split_file_line_col(rest)?;
            return Some(ParsedStackFrame {
                function_name: None,
                file,
                line: ln,
                column: col,
            });
        }

        // SpiderMonkey / JSC format: `fnName@file:line:col`
        if let Some(at_pos) = trimmed.find('@') {
            let fn_name = trimmed[..at_pos].trim();
            let loc = &trimmed[at_pos + 1..];
            let (file, ln, col) = Self::split_file_line_col(loc)?;
            return Some(ParsedStackFrame {
                function_name: if fn_name.is_empty() {
                    None
                } else {
                    Some(fn_name.to_string())
                },
                file,
                line: ln,
                column: col,
            });
        }

        None
    }

    fn split_file_line_col(loc: &str) -> Option<(String, u32, u32)> {
        let last_colon = loc.rfind(':')?;
        let col: u32 = loc[last_colon + 1..].parse().ok()?;
        let before_col = &loc[..last_colon];
        let prev_colon = before_col.rfind(':')?;
        let line: u32 = before_col[prev_colon + 1..].parse().ok()?;
        let file = before_col[..prev_colon].to_string();
        if file.is_empty() {
            return None;
        }
        Some((file, line, col))
    }

    /// Symbolicates a single parsed stack frame (converting 1-based JS stack
    /// coordinates to 0-based ECMA-426 lookup coordinates and back).
    pub fn symbolicate_frame(&self, frame: &ParsedStackFrame) -> SymbolicatedFrame {
        if let Some(map) = self.maps.get(&frame.file) {
            let gen_line_0 = frame.line.saturating_sub(1);
            let gen_col_0 = frame.column.saturating_sub(1);
            if let Some(orig) =
                map.original_position_for(gen_line_0, gen_col_0, LookupBias::GreatestLowerBound)
            {
                return SymbolicatedFrame {
                    function_name: orig.name.or_else(|| frame.function_name.clone()),
                    file: orig.source,
                    line: orig.orig_line.saturating_add(1),
                    column: orig.orig_col.saturating_add(1),
                    symbolicated: true,
                    ignored: orig.ignored,
                    source_excerpt: orig.source_line_text,
                };
            }
        }
        SymbolicatedFrame {
            function_name: frame.function_name.clone(),
            file: frame.file.clone(),
            line: frame.line,
            column: frame.column,
            symbolicated: false,
            ignored: false,
            source_excerpt: None,
        }
    }

    /// Rewrites an entire multi-line JavaScript stack trace string, preserving
    /// error header lines and non-frame lines verbatim while rewriting every
    /// recognized stack frame.
    pub fn symbolicate_stack_trace(&self, stack_trace: &str) -> String {
        let mut out = String::with_capacity(stack_trace.len() + 128);
        for (idx, line) in stack_trace.lines().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            if let Some(parsed) = Self::parse_frame_line(line) {
                let sym = self.symbolicate_frame(&parsed);
                let ignored_tag = if sym.ignored { " [ignored]" } else { "" };
                match sym.function_name {
                    Some(ref name) => {
                        let _ = write!(
                            out,
                            "    at {} ({}:{}:{}){}",
                            name, sym.file, sym.line, sym.column, ignored_tag
                        );
                    }
                    None => {
                        let _ = write!(
                            out,
                            "    at {}:{}:{}{}",
                            sym.file, sym.line, sym.column, ignored_tag
                        );
                    }
                }
            } else {
                out.push_str(line);
            }
        }
        out
    }
}

// --- Zero-dependency strict JSON parser/writer for SourceMap v3 ---

#[derive(Debug, Clone)]
enum MiniJson {
    Null,
    Bool,
    Number(f64),
    String(String),
    Array(Vec<MiniJson>),
    Object(BTreeMap<String, MiniJson>),
}

struct MiniJsonParser<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> MiniJsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            src: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len()
            && matches!(self.src[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn expect_eof(&mut self) -> Result<(), SourceMapError> {
        self.skip_ws();
        if self.pos != self.src.len() {
            return Err(SourceMapError::JsonSyntax {
                offset: self.pos,
                message: "trailing characters after JSON value".to_string(),
            });
        }
        Ok(())
    }

    fn parse_value(&mut self) -> Result<MiniJson, SourceMapError> {
        self.skip_ws();
        if self.pos >= self.src.len() {
            return Err(SourceMapError::JsonSyntax {
                offset: self.pos,
                message: "unexpected end of JSON".to_string(),
            });
        }
        match self.src[self.pos] {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(MiniJson::String),
            b't' => self.parse_literal(b"true", MiniJson::Bool),
            b'f' => self.parse_literal(b"false", MiniJson::Bool),
            b'n' => self.parse_literal(b"null", MiniJson::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(SourceMapError::JsonSyntax {
                offset: self.pos,
                message: format!("unexpected byte 0x{:02x}", other),
            }),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: MiniJson) -> Result<MiniJson, SourceMapError> {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(SourceMapError::JsonSyntax {
                offset: self.pos,
                message: "invalid JSON literal".to_string(),
            })
        }
    }

    fn parse_object(&mut self) -> Result<MiniJson, SourceMapError> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.pos < self.src.len() && self.src[self.pos] == b'}' {
            self.pos += 1;
            return Ok(MiniJson::Object(map));
        }
        loop {
            self.skip_ws();
            if self.pos >= self.src.len() || self.src[self.pos] != b'"' {
                return Err(SourceMapError::JsonSyntax {
                    offset: self.pos,
                    message: "expected object key string".to_string(),
                });
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.pos >= self.src.len() || self.src[self.pos] != b':' {
                return Err(SourceMapError::JsonSyntax {
                    offset: self.pos,
                    message: "expected ':' after object key".to_string(),
                });
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            if self.pos >= self.src.len() {
                return Err(SourceMapError::JsonSyntax {
                    offset: self.pos,
                    message: "unterminated JSON object".to_string(),
                });
            }
            match self.src[self.pos] {
                b',' => self.pos += 1,
                b'}' => {
                    self.pos += 1;
                    return Ok(MiniJson::Object(map));
                }
                _ => {
                    return Err(SourceMapError::JsonSyntax {
                        offset: self.pos,
                        message: "expected ',' or '}' in JSON object".to_string(),
                    });
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<MiniJson, SourceMapError> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.pos < self.src.len() && self.src[self.pos] == b']' {
            self.pos += 1;
            return Ok(MiniJson::Array(items));
        }
        loop {
            let val = self.parse_value()?;
            items.push(val);
            self.skip_ws();
            if self.pos >= self.src.len() {
                return Err(SourceMapError::JsonSyntax {
                    offset: self.pos,
                    message: "unterminated JSON array".to_string(),
                });
            }
            match self.src[self.pos] {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Ok(MiniJson::Array(items));
                }
                _ => {
                    return Err(SourceMapError::JsonSyntax {
                        offset: self.pos,
                        message: "expected ',' or ']' in JSON array".to_string(),
                    });
                }
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, SourceMapError> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        while self.pos < self.src.len() {
            let b = self.src[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.src.len() {
                    return Err(SourceMapError::JsonSyntax {
                        offset: self.pos,
                        message: "unterminated escape sequence".to_string(),
                    });
                }
                let esc = self.src[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate: must be followed by `\uXXXX` low surrogate.
                            if self.pos + 2 <= self.src.len()
                                && self.src[self.pos] == b'\\'
                                && self.src[self.pos + 1] == b'u'
                            {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((u32::from(code) - 0xD800) << 10)
                                            | (u32::from(low) - 0xDC00));
                                    if let Some(ch) = char::from_u32(combined) {
                                        out.push(ch);
                                        continue;
                                    }
                                }
                            }
                            return Err(SourceMapError::JsonSyntax {
                                offset: self.pos,
                                message: "invalid UTF-16 surrogate pair".to_string(),
                            });
                        }
                        let ch = char::from_u32(u32::from(code)).ok_or_else(|| {
                            SourceMapError::JsonSyntax {
                                offset: self.pos,
                                message: "invalid unicode scalar".to_string(),
                            }
                        })?;
                        out.push(ch);
                    }
                    _ => {
                        return Err(SourceMapError::JsonSyntax {
                            offset: self.pos,
                            message: "invalid string escape".to_string(),
                        });
                    }
                }
            } else if b < 0x20 {
                return Err(SourceMapError::JsonSyntax {
                    offset: self.pos,
                    message: "unescaped control character in JSON string".to_string(),
                });
            } else {
                // Copy UTF-8 chunk until quote, backslash, or control char.
                let start = self.pos;
                while self.pos < self.src.len()
                    && self.src[self.pos] != b'"'
                    && self.src[self.pos] != b'\\'
                    && self.src[self.pos] >= 0x20
                {
                    self.pos += 1;
                }
                let s = std::str::from_utf8(&self.src[start..self.pos]).map_err(|_| {
                    SourceMapError::JsonSyntax {
                        offset: start,
                        message: "invalid UTF-8 in JSON string".to_string(),
                    }
                })?;
                out.push_str(s);
            }
        }
        Err(SourceMapError::JsonSyntax {
            offset: self.pos,
            message: "unterminated JSON string".to_string(),
        })
    }

    fn parse_hex4(&mut self) -> Result<u16, SourceMapError> {
        if self.pos + 4 > self.src.len() {
            return Err(SourceMapError::JsonSyntax {
                offset: self.pos,
                message: "truncated \\uXXXX escape".to_string(),
            });
        }
        let s = std::str::from_utf8(&self.src[self.pos..self.pos + 4]).map_err(|_| {
            SourceMapError::JsonSyntax {
                offset: self.pos,
                message: "non-ASCII hex escape".to_string(),
            }
        })?;
        self.pos += 4;
        u16::from_str_radix(s, 16).map_err(|_| SourceMapError::JsonSyntax {
            offset: self.pos,
            message: "invalid hex digit in \\uXXXX".to_string(),
        })
    }

    fn parse_number(&mut self) -> Result<MiniJson, SourceMapError> {
        let start = self.pos;
        if self.src[self.pos] == b'-' {
            self.pos += 1;
        }
        while self.pos < self.src.len()
            && matches!(
                self.src[self.pos],
                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
            )
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.src[start..self.pos]).map_err(|_| {
            SourceMapError::JsonSyntax {
                offset: start,
                message: "invalid UTF-8 in number".to_string(),
            }
        })?;
        let n: f64 = s.parse().map_err(|_| SourceMapError::JsonSyntax {
            offset: start,
            message: format!("invalid JSON number '{}'", s),
        })?;
        Ok(MiniJson::Number(n))
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}


// ============================================================================
// SECTION 4: Binary Structured Clone Wire Codec
// ============================================================================

/// Magic header for `priti12` binary structured clone payloads (`"PRSC"`).
pub const WIRE_MAGIC: [u8; 4] = *b"PRSC";
/// Current binary wire format version.
pub const WIRE_VERSION: u16 = 1;

/// Unique heap object handle within a `WireGraph`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WireObjectId(pub u32);

/// TypedArray / DataView element kind for structured clone binary wire payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WireTypedArrayKind {
    Int8 = 1,
    Uint8 = 2,
    Uint8Clamped = 3,
    Int16 = 4,
    Uint16 = 5,
    Int32 = 6,
    Uint32 = 7,
    Float16 = 8,
    Float32 = 9,
    Float64 = 10,
    BigInt64 = 11,
    BigUint64 = 12,
    DataView = 13,
}

impl WireTypedArrayKind {
    /// Returns the element byte width (1 for `DataView`).
    #[inline]
    pub const fn element_size(self) -> u32 {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped | Self::DataView => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    /// Decodes a wire byte into a `WireTypedArrayKind`.
    pub const fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Int8),
            2 => Some(Self::Uint8),
            3 => Some(Self::Uint8Clamped),
            4 => Some(Self::Int16),
            5 => Some(Self::Uint16),
            6 => Some(Self::Int32),
            7 => Some(Self::Uint32),
            8 => Some(Self::Float16),
            9 => Some(Self::Float32),
            10 => Some(Self::Float64),
            11 => Some(Self::BigInt64),
            12 => Some(Self::BigUint64),
            13 => Some(Self::DataView),
            _ => None,
        }
    }
}

/// Standard ECMAScript `Error` subtype tag preserved across structured clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WireErrorKind {
    Error = 1,
    EvalError = 2,
    RangeError = 3,
    ReferenceError = 4,
    SyntaxError = 5,
    TypeError = 6,
    UriError = 7,
    AggregateError = 8,
}

impl WireErrorKind {
    /// Decodes a wire byte into a `WireErrorKind`.
    pub const fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Self::Error),
            2 => Some(Self::EvalError),
            3 => Some(Self::RangeError),
            4 => Some(Self::ReferenceError),
            5 => Some(Self::SyntaxError),
            6 => Some(Self::TypeError),
            7 => Some(Self::UriError),
            8 => Some(Self::AggregateError),
            _ => None,
        }
    }
}

/// Value node in a `WireGraph` (primitives inline; reference types via `WireObjectId`).
#[derive(Debug, Clone, PartialEq)]
pub enum WireValue {
    /// `undefined`
    Undefined,
    /// `null`
    Null,
    /// Boolean primitive.
    Bool(bool),
    /// 32-bit signed integer.
    Int32(i32),
    /// IEEE-754 64-bit float (preserves `-0.0` and `NaN` bit patterns).
    Float64(f64),
    /// Arbitrary-precision `BigInt` (`negative`, little-endian 64-bit limbs).
    BigInt {
        /// Sign bit (`false` for zero or positive).
        negative: bool,
        /// Little-endian 64-bit magnitude limbs (empty for `0n`).
        limbs: Vec<u64>,
    },
    /// UTF-8 string primitive.
    String(String),
    /// `Date` object storing epoch milliseconds (`f64`, may be `NaN`).
    Date(f64),
    /// `RegExp` object storing pattern and validated flags.
    RegExp {
        /// Pattern source string.
        pattern: String,
        /// Flags string (`d`, `g`, `i`, `m`, `s`, `u`, `v`, `y`).
        flags: String,
    },
    /// Reference to a heap object (`Object`, `Array`, `Map`, `Set`, `ArrayBuffer`,
    /// `TypedArray`, or `Error`) stored in `WireGraph::objects`.
    HeapRef(WireObjectId),
}

/// Reference-counted / cyclic heap object stored inside `WireGraph`.
#[derive(Debug, Clone, PartialEq)]
pub enum WireHeapObject {
    /// Plain key-value object preserving insertion order.
    Object(Vec<(String, WireValue)>),
    /// Dense array (sparse holes represented as `Option::None`).
    Array(Vec<Option<WireValue>>),
    /// `Map` preserving insertion order with arbitrary keys (including cyclic objects).
    Map(Vec<(WireValue, WireValue)>),
    /// `Set` preserving insertion order with arbitrary elements.
    Set(Vec<WireValue>),
    /// Raw `ArrayBuffer` backing store.
    ArrayBuffer(Vec<u8>),
    /// `TypedArray` or `DataView` referencing an `ArrayBuffer` `WireObjectId`.
    TypedArray {
        /// Element / view kind.
        kind: WireTypedArrayKind,
        /// Backing `ArrayBuffer` object ID.
        buffer_id: WireObjectId,
        /// Byte offset into the backing buffer.
        byte_offset: u32,
        /// Byte length of the view.
        byte_length: u32,
    },
    /// Structured-cloned `Error` object (supports cyclic `.cause`).
    Error {
        /// Error constructor kind.
        kind: WireErrorKind,
        /// Optional message string.
        message: Option<String>,
        /// Optional stack trace string.
        stack: Option<String>,
        /// Optional `cause` value.
        cause: Option<WireValue>,
    },
}

/// Complete structured-clone object graph with a root `WireValue` and an arena
/// of potentially cyclic `WireHeapObject`s.
#[derive(Debug, Clone, PartialEq)]
pub struct WireGraph {
    /// Root value of the serialized payload.
    pub root: WireValue,
    /// Arena of heap objects referenced by `WireValue::HeapRef`.
    pub objects: BTreeMap<WireObjectId, WireHeapObject>,
    next_id: u32,
}

impl WireGraph {
    /// Creates a new `WireGraph` initialized with a root value and empty heap.
    pub fn new(root: WireValue) -> Self {
        Self {
            root,
            objects: BTreeMap::new(),
            next_id: 1,
        }
    }

    /// Allocates a new heap object in the arena and returns its `WireObjectId`.
    pub fn alloc(&mut self, obj: WireHeapObject) -> WireObjectId {
        let id = WireObjectId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.objects.insert(id, obj);
        id
    }

    /// Replaces the contents of an already-allocated heap object (essential for
    /// constructing cyclic graphs like `obj.self = obj`).
    pub fn set_object(&mut self, id: WireObjectId, obj: WireHeapObject) {
        if id.0 >= self.next_id {
            self.next_id = id.0.saturating_add(1);
        }
        self.objects.insert(id, obj);
    }

    /// Looks up a heap object by ID.
    pub fn get(&self, id: WireObjectId) -> Option<&WireHeapObject> {
        self.objects.get(&id)
    }

    /// Cycle-safe structural isomorphism equality between two `WireGraph`s.
    ///
    /// Two cyclic graphs are considered equal iff there exists a bijection
    /// between their reachable `WireObjectId`s preserving all tags, primitives,
    /// `f64` bit patterns (including `-0.0` and `NaN`), property/entry order,
    /// and cycle topology.
    pub fn deep_equals(&self, other: &Self) -> bool {
        let mut mapping: HashMap<WireObjectId, WireObjectId> = HashMap::new();
        let mut reverse: HashMap<WireObjectId, WireObjectId> = HashMap::new();
        self.val_eq(&self.root, other, &other.root, &mut mapping, &mut reverse)
    }

    fn val_eq(
        &self,
        a: &WireValue,
        other: &Self,
        b: &WireValue,
        mapping: &mut HashMap<WireObjectId, WireObjectId>,
        reverse: &mut HashMap<WireObjectId, WireObjectId>,
    ) -> bool {
        match (a, b) {
            (WireValue::Undefined, WireValue::Undefined)
            | (WireValue::Null, WireValue::Null) => true,
            (WireValue::Bool(x), WireValue::Bool(y)) => x == y,
            (WireValue::Int32(x), WireValue::Int32(y)) => x == y,
            (WireValue::Float64(x), WireValue::Float64(y)) => {
                if x.is_nan() && y.is_nan() {
                    true
                } else {
                    x.to_bits() == y.to_bits()
                }
            }
            (
                WireValue::BigInt {
                    negative: n1,
                    limbs: l1,
                },
                WireValue::BigInt {
                    negative: n2,
                    limbs: l2,
                },
            ) => n1 == n2 && l1 == l2,
            (WireValue::String(x), WireValue::String(y)) => x == y,
            (WireValue::Date(x), WireValue::Date(y)) => {
                if x.is_nan() && y.is_nan() {
                    true
                } else {
                    x.to_bits() == y.to_bits()
                }
            }
            (
                WireValue::RegExp {
                    pattern: p1,
                    flags: f1,
                },
                WireValue::RegExp {
                    pattern: p2,
                    flags: f2,
                },
            ) => p1 == p2 && f1 == f2,
            (WireValue::HeapRef(id_a), WireValue::HeapRef(id_b)) => {
                if let Some(&mapped) = mapping.get(id_a) {
                    return mapped == *id_b;
                }
                if reverse.contains_key(id_b) {
                    return false;
                }
                mapping.insert(*id_a, *id_b);
                reverse.insert(*id_b, *id_a);
                let (Some(obj_a), Some(obj_b)) = (self.get(*id_a), other.get(*id_b)) else {
                    return false;
                };
                match (obj_a, obj_b) {
                    (WireHeapObject::Object(pa), WireHeapObject::Object(pb)) => {
                        pa.len() == pb.len()
                            && pa.iter().zip(pb.iter()).all(|((ka, va), (kb, vb))| {
                                ka == kb && self.val_eq(va, other, vb, mapping, reverse)
                            })
                    }
                    (WireHeapObject::Array(ea), WireHeapObject::Array(eb)) => {
                        ea.len() == eb.len()
                            && ea.iter().zip(eb.iter()).all(|(va, vb)| match (va, vb) {
                                (None, None) => true,
                                (Some(x), Some(y)) => self.val_eq(x, other, y, mapping, reverse),
                                _ => false,
                            })
                    }
                    (WireHeapObject::Map(ma), WireHeapObject::Map(mb)) => {
                        ma.len() == mb.len()
                            && ma.iter().zip(mb.iter()).all(|((ka, va), (kb, vb))| {
                                self.val_eq(ka, other, kb, mapping, reverse)
                                    && self.val_eq(va, other, vb, mapping, reverse)
                            })
                    }
                    (WireHeapObject::Set(sa), WireHeapObject::Set(sb)) => {
                        sa.len() == sb.len()
                            && sa
                                .iter()
                                .zip(sb.iter())
                                .all(|(va, vb)| self.val_eq(va, other, vb, mapping, reverse))
                    }
                    (WireHeapObject::ArrayBuffer(ba), WireHeapObject::ArrayBuffer(bb)) => ba == bb,
                    (
                        WireHeapObject::TypedArray {
                            kind: ka,
                            buffer_id: ba,
                            byte_offset: oa,
                            byte_length: la,
                        },
                        WireHeapObject::TypedArray {
                            kind: kb,
                            buffer_id: bb,
                            byte_offset: ob,
                            byte_length: lb,
                        },
                    ) => {
                        ka == kb
                            && oa == ob
                            && la == lb
                            && self.val_eq(
                                &WireValue::HeapRef(*ba),
                                other,
                                &WireValue::HeapRef(*bb),
                                mapping,
                                reverse,
                            )
                    }
                    (
                        WireHeapObject::Error {
                            kind: ka,
                            message: ma,
                            stack: sa,
                            cause: ca,
                        },
                        WireHeapObject::Error {
                            kind: kb,
                            message: mb,
                            stack: sb,
                            cause: cb,
                        },
                    ) => {
                        ka == kb
                            && ma == mb
                            && sa == sb
                            && match (ca, cb) {
                                (None, None) => true,
                                (Some(x), Some(y)) => self.val_eq(x, other, y, mapping, reverse),
                                _ => false,
                            }
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// Errors returned by `StructuredWireEncoder` and `StructuredWireDecoder`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// Payload did not begin with `WIRE_MAGIC` (`"PRSC"`).
    InvalidMagic,
    /// Unsupported wire format version.
    UnsupportedVersion(u16),
    /// Input ended unexpectedly while reading a value or length.
    UnexpectedEof,
    /// Unknown or malformed wire type tag.
    InvalidTag(u8),
    /// String payload was not valid UTF-8.
    InvalidUtf8,
    /// Referenced a `WireObjectId` not present in the graph or wire table.
    InvalidObjectRef(u32),
    /// Nesting depth exceeded `WireCodecLimits::max_depth`.
    MaxDepthExceeded(usize),
    /// Object count exceeded `WireCodecLimits::max_objects`.
    MaxObjectsExceeded(usize),
    /// Output or input byte length exceeded `WireCodecLimits::max_total_bytes`.
    MaxBytesExceeded(usize),
    /// Collection (Array/Object/Map/Set) length exceeded `max_collection_len`.
    MaxCollectionLenExceeded(usize),
    /// String byte length exceeded `max_string_bytes`.
    MaxStringBytesExceeded(usize),
    /// BigInt limb count exceeded `max_bigint_limbs`.
    MaxBigIntLimbsExceeded(usize),
    /// Payload contained unconsumed trailing bytes after root value.
    TrailingBytes(usize),
    /// TypedArray `byte_offset`/`byte_length` invalid for its backing `ArrayBuffer`.
    InvalidTypedArrayBounds,
    /// TypedArray referenced a non-`ArrayBuffer` object ID.
    TypedArrayInvalidBuffer(u32),
    /// Malformed LEB128 varint (overflowed `u64` or truncated).
    InvalidVarint,
    /// Invalid or duplicate `RegExp` flags.
    InvalidRegExpFlags(String),
    /// Unknown `WireTypedArrayKind` tag.
    InvalidTypedArrayKind(u8),
    /// Unknown `WireErrorKind` tag.
    InvalidErrorKind(u8),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic => write!(f, "invalid structured clone wire magic header"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported wire version {}", v),
            Self::UnexpectedEof => write!(f, "unexpected end of wire payload"),
            Self::InvalidTag(t) => write!(f, "invalid wire tag 0x{:02x}", t),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 in wire string"),
            Self::InvalidObjectRef(id) => write!(f, "invalid wire object reference {}", id),
            Self::MaxDepthExceeded(d) => write!(f, "max structured clone depth {} exceeded", d),
            Self::MaxObjectsExceeded(n) => write!(f, "max structured clone objects {} exceeded", n),
            Self::MaxBytesExceeded(b) => write!(f, "max structured clone bytes {} exceeded", b),
            Self::MaxCollectionLenExceeded(n) => {
                write!(f, "max structured clone collection length {} exceeded", n)
            }
            Self::MaxStringBytesExceeded(n) => {
                write!(f, "max structured clone string bytes {} exceeded", n)
            }
            Self::MaxBigIntLimbsExceeded(n) => {
                write!(f, "max structured clone BigInt limbs {} exceeded", n)
            }
            Self::TrailingBytes(n) => write!(f, "{} trailing bytes after root wire value", n),
            Self::InvalidTypedArrayBounds => write!(f, "invalid TypedArray byte bounds/alignment"),
            Self::TypedArrayInvalidBuffer(id) => {
                write!(f, "TypedArray buffer {} is not an ArrayBuffer", id)
            }
            Self::InvalidVarint => write!(f, "invalid LEB128 varint"),
            Self::InvalidRegExpFlags(fl) => write!(f, "invalid RegExp flags '{}'", fl),
            Self::InvalidTypedArrayKind(k) => write!(f, "invalid TypedArray kind {}", k),
            Self::InvalidErrorKind(k) => write!(f, "invalid Error kind {}", k),
        }
    }
}

impl std::error::Error for WireError {}

/// Strict safety and resource limits enforced during encoding and decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireCodecLimits {
    /// Maximum recursive nesting depth.
    pub max_depth: usize,
    /// Maximum distinct heap objects allowed in a single payload.
    pub max_objects: usize,
    /// Maximum total encoded payload size in bytes.
    pub max_total_bytes: usize,
    /// Maximum entries/elements per Object, Array, Map, or Set.
    pub max_collection_len: usize,
    /// Maximum byte length of a single string or ArrayBuffer.
    pub max_string_bytes: usize,
    /// Maximum 64-bit limbs in a single `BigInt`.
    pub max_bigint_limbs: usize,
    /// Whether decoder rejects unconsumed trailing bytes.
    pub reject_trailing_bytes: bool,
}

impl Default for WireCodecLimits {
    fn default() -> Self {
        Self {
            max_depth: 128,
            max_objects: 100_000,
            max_total_bytes: 16 * 1024 * 1024,
            max_collection_len: 100_000,
            max_string_bytes: 4 * 1024 * 1024,
            max_bigint_limbs: 4096,
            reject_trailing_bytes: true,
        }
    }
}

// Wire type tags.
const TAG_UNDEFINED: u8 = 0x01;
const TAG_NULL: u8 = 0x02;
const TAG_BOOL_FALSE: u8 = 0x03;
const TAG_BOOL_TRUE: u8 = 0x04;
const TAG_INT32: u8 = 0x05;
const TAG_FLOAT64: u8 = 0x06;
const TAG_BIGINT: u8 = 0x07;
const TAG_STRING: u8 = 0x08;
const TAG_DATE: u8 = 0x09;
const TAG_REGEXP: u8 = 0x0A;
const TAG_OBJECT_REF: u8 = 0x10;
const TAG_OBJECT: u8 = 0x11;
const TAG_ARRAY: u8 = 0x12;
const TAG_MAP: u8 = 0x13;
const TAG_SET: u8 = 0x14;
const TAG_ARRAY_BUFFER: u8 = 0x15;
const TAG_TYPED_ARRAY: u8 = 0x16;
const TAG_ERROR: u8 = 0x17;
const TAG_ARRAY_HOLE: u8 = 0x18;

fn validate_regexp_flags(flags: &str) -> Result<(), WireError> {
    let mut seen = [false; 8];
    let mut has_u = false;
    let mut has_v = false;
    for b in flags.bytes() {
        let idx = match b {
            b'd' => 0,
            b'g' => 1,
            b'i' => 2,
            b'm' => 3,
            b's' => 4,
            b'u' => {
                has_u = true;
                5
            }
            b'v' => {
                has_v = true;
                6
            }
            b'y' => 7,
            _ => return Err(WireError::InvalidRegExpFlags(flags.to_string())),
        };
        if seen[idx] {
            return Err(WireError::InvalidRegExpFlags(flags.to_string()));
        }
        seen[idx] = true;
    }
    if has_u && has_v {
        return Err(WireError::InvalidRegExpFlags(flags.to_string()));
    }
    Ok(())
}

/// Compact binary structured-clone serializer with cyclic object-ID reference
/// table and strict bounds enforcement.
#[derive(Debug, Clone)]
pub struct StructuredWireEncoder {
    limits: WireCodecLimits,
}

impl Default for StructuredWireEncoder {
    fn default() -> Self {
        Self::new(WireCodecLimits::default())
    }
}

impl StructuredWireEncoder {
    /// Creates a new encoder with the specified `WireCodecLimits`.
    pub fn new(limits: WireCodecLimits) -> Self {
        Self { limits }
    }

    /// Serializes `graph` into a compact binary structured-clone wire payload.
    pub fn encode(&self, graph: &WireGraph) -> Result<Vec<u8>, WireError> {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(&WIRE_MAGIC);
        buf.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // reserved flags

        let mut ref_table: HashMap<WireObjectId, u32> = HashMap::new();
        self.encode_value(&graph.root, graph, &mut buf, &mut ref_table, 0)?;
        if buf.len() > self.limits.max_total_bytes {
            return Err(WireError::MaxBytesExceeded(self.limits.max_total_bytes));
        }
        Ok(buf)
    }

    fn check_byte_limit(&self, buf: &[u8], extra: usize) -> Result<(), WireError> {
        if buf.len().saturating_add(extra) > self.limits.max_total_bytes {
            return Err(WireError::MaxBytesExceeded(self.limits.max_total_bytes));
        }
        Ok(())
    }

    fn write_varint(&self, buf: &mut Vec<u8>, mut val: u64) -> Result<(), WireError> {
        self.check_byte_limit(buf, 10)?;
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if val == 0 {
                break;
            }
        }
        Ok(())
    }

    fn write_string(&self, buf: &mut Vec<u8>, s: &str) -> Result<(), WireError> {
        if s.len() > self.limits.max_string_bytes {
            return Err(WireError::MaxStringBytesExceeded(
                self.limits.max_string_bytes,
            ));
        }
        self.write_varint(buf, s.len() as u64)?;
        self.check_byte_limit(buf, s.len())?;
        buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    fn encode_value(
        &self,
        val: &WireValue,
        graph: &WireGraph,
        buf: &mut Vec<u8>,
        ref_table: &mut HashMap<WireObjectId, u32>,
        depth: usize,
    ) -> Result<(), WireError> {
        if depth > self.limits.max_depth {
            return Err(WireError::MaxDepthExceeded(self.limits.max_depth));
        }
        self.check_byte_limit(buf, 1)?;
        match val {
            WireValue::Undefined => buf.push(TAG_UNDEFINED),
            WireValue::Null => buf.push(TAG_NULL),
            WireValue::Bool(false) => buf.push(TAG_BOOL_FALSE),
            WireValue::Bool(true) => buf.push(TAG_BOOL_TRUE),
            WireValue::Int32(i) => {
                buf.push(TAG_INT32);
                self.check_byte_limit(buf, 4)?;
                buf.extend_from_slice(&i.to_le_bytes());
            }
            WireValue::Float64(f) => {
                buf.push(TAG_FLOAT64);
                self.check_byte_limit(buf, 8)?;
                buf.extend_from_slice(&f.to_bits().to_le_bytes());
            }
            WireValue::BigInt { negative, limbs } => {
                if limbs.len() > self.limits.max_bigint_limbs {
                    return Err(WireError::MaxBigIntLimbsExceeded(
                        self.limits.max_bigint_limbs,
                    ));
                }
                buf.push(TAG_BIGINT);
                self.check_byte_limit(buf, 1 + limbs.len() * 8)?;
                buf.push(u8::from(*negative && !limbs.is_empty()));
                self.write_varint(buf, limbs.len() as u64)?;
                for &limb in limbs {
                    buf.extend_from_slice(&limb.to_le_bytes());
                }
            }
            WireValue::String(s) => {
                buf.push(TAG_STRING);
                self.write_string(buf, s)?;
            }
            WireValue::Date(ms) => {
                buf.push(TAG_DATE);
                self.check_byte_limit(buf, 8)?;
                buf.extend_from_slice(&ms.to_bits().to_le_bytes());
            }
            WireValue::RegExp { pattern, flags } => {
                validate_regexp_flags(flags)?;
                buf.push(TAG_REGEXP);
                self.write_string(buf, pattern)?;
                self.write_string(buf, flags)?;
            }
            WireValue::HeapRef(obj_id) => {
                if let Some(&wire_id) = ref_table.get(obj_id) {
                    buf.push(TAG_OBJECT_REF);
                    self.write_varint(buf, u64::from(wire_id))?;
                    return Ok(());
                }
                if ref_table.len() >= self.limits.max_objects {
                    return Err(WireError::MaxObjectsExceeded(self.limits.max_objects));
                }
                let obj = graph
                    .get(*obj_id)
                    .ok_or(WireError::InvalidObjectRef(obj_id.0))?;
                // Pre-register BEFORE encoding children so cycles emit TAG_OBJECT_REF!
                let wire_id = ref_table.len() as u32;
                ref_table.insert(*obj_id, wire_id);

                match obj {
                    WireHeapObject::Object(props) => {
                        if props.len() > self.limits.max_collection_len {
                            return Err(WireError::MaxCollectionLenExceeded(
                                self.limits.max_collection_len,
                            ));
                        }
                        buf.push(TAG_OBJECT);
                        self.write_varint(buf, props.len() as u64)?;
                        for (k, v) in props {
                            self.write_string(buf, k)?;
                            self.encode_value(v, graph, buf, ref_table, depth + 1)?;
                        }
                    }
                    WireHeapObject::Array(elems) => {
                        if elems.len() > self.limits.max_collection_len {
                            return Err(WireError::MaxCollectionLenExceeded(
                                self.limits.max_collection_len,
                            ));
                        }
                        buf.push(TAG_ARRAY);
                        self.write_varint(buf, elems.len() as u64)?;
                        for elem in elems {
                            match elem {
                                Some(v) => self.encode_value(v, graph, buf, ref_table, depth + 1)?,
                                None => {
                                    self.check_byte_limit(buf, 1)?;
                                    buf.push(TAG_ARRAY_HOLE);
                                }
                            }
                        }
                    }
                    WireHeapObject::Map(entries) => {
                        if entries.len() > self.limits.max_collection_len {
                            return Err(WireError::MaxCollectionLenExceeded(
                                self.limits.max_collection_len,
                            ));
                        }
                        buf.push(TAG_MAP);
                        self.write_varint(buf, entries.len() as u64)?;
                        for (k, v) in entries {
                            self.encode_value(k, graph, buf, ref_table, depth + 1)?;
                            self.encode_value(v, graph, buf, ref_table, depth + 1)?;
                        }
                    }
                    WireHeapObject::Set(items) => {
                        if items.len() > self.limits.max_collection_len {
                            return Err(WireError::MaxCollectionLenExceeded(
                                self.limits.max_collection_len,
                            ));
                        }
                        buf.push(TAG_SET);
                        self.write_varint(buf, items.len() as u64)?;
                        for item in items {
                            self.encode_value(item, graph, buf, ref_table, depth + 1)?;
                        }
                    }
                    WireHeapObject::ArrayBuffer(bytes) => {
                        if bytes.len() > self.limits.max_string_bytes {
                            return Err(WireError::MaxStringBytesExceeded(
                                self.limits.max_string_bytes,
                            ));
                        }
                        buf.push(TAG_ARRAY_BUFFER);
                        self.write_varint(buf, bytes.len() as u64)?;
                        self.check_byte_limit(buf, bytes.len())?;
                        buf.extend_from_slice(bytes);
                    }
                    WireHeapObject::TypedArray {
                        kind,
                        buffer_id,
                        byte_offset,
                        byte_length,
                    } => {
                        // Validate bounds against backing buffer before writing.
                        let backing_len = match graph.get(*buffer_id) {
                            Some(WireHeapObject::ArrayBuffer(b)) => b.len(),
                            _ => return Err(WireError::TypedArrayInvalidBuffer(buffer_id.0)),
                        };
                        let elem_size = kind.element_size();
                        if (*byte_offset % elem_size) != 0
                            || (*byte_length % elem_size) != 0
                            || (*byte_offset as usize).saturating_add(*byte_length as usize)
                                > backing_len
                        {
                            return Err(WireError::InvalidTypedArrayBounds);
                        }
                        buf.push(TAG_TYPED_ARRAY);
                        self.check_byte_limit(buf, 1)?;
                        buf.push(*kind as u8);
                        self.write_varint(buf, u64::from(*byte_offset))?;
                        self.write_varint(buf, u64::from(*byte_length))?;
                        self.encode_value(
                            &WireValue::HeapRef(*buffer_id),
                            graph,
                            buf,
                            ref_table,
                            depth + 1,
                        )?;
                    }
                    WireHeapObject::Error {
                        kind,
                        message,
                        stack,
                        cause,
                    } => {
                        buf.push(TAG_ERROR);
                        let mut flags = 0u8;
                        if message.is_some() {
                            flags |= 1;
                        }
                        if stack.is_some() {
                            flags |= 2;
                        }
                        if cause.is_some() {
                            flags |= 4;
                        }
                        self.check_byte_limit(buf, 2)?;
                        buf.push(*kind as u8);
                        buf.push(flags);
                        if let Some(m) = message {
                            self.write_string(buf, m)?;
                        }
                        if let Some(s) = stack {
                            self.write_string(buf, s)?;
                        }
                        if let Some(c) = cause {
                            self.encode_value(c, graph, buf, ref_table, depth + 1)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Fuzz-hardened binary structured-clone deserializer enforcing strict bounds,
/// depth limits, UTF-8 validity, and cyclic object-reference resolution.
#[derive(Debug, Clone)]
pub struct StructuredWireDecoder {
    limits: WireCodecLimits,
}

impl Default for StructuredWireDecoder {
    fn default() -> Self {
        Self::new(WireCodecLimits::default())
    }
}

impl StructuredWireDecoder {
    /// Creates a new decoder with the specified `WireCodecLimits`.
    pub fn new(limits: WireCodecLimits) -> Self {
        Self { limits }
    }

    /// Decodes a binary structured-clone payload into a `WireGraph`.
    pub fn decode(&self, data: &[u8]) -> Result<WireGraph, WireError> {
        if data.len() > self.limits.max_total_bytes {
            return Err(WireError::MaxBytesExceeded(self.limits.max_total_bytes));
        }
        if data.len() < 8 {
            return Err(WireError::UnexpectedEof);
        }
        if data[0..4] != WIRE_MAGIC {
            return Err(WireError::InvalidMagic);
        }
        let version = u16::from_le_bytes([data[4], data[5]]);
        if version != WIRE_VERSION {
            return Err(WireError::UnsupportedVersion(version));
        }
        let mut cursor = 8usize;
        let mut graph = WireGraph::new(WireValue::Undefined);
        let mut id_table: Vec<WireObjectId> = Vec::new();

        let root = self.decode_value(data, &mut cursor, &mut graph, &mut id_table, 0)?;
        if self.limits.reject_trailing_bytes && cursor < data.len() {
            return Err(WireError::TrailingBytes(data.len() - cursor));
        }
        graph.root = root;
        Ok(graph)
    }

    fn read_u8(&self, data: &[u8], cursor: &mut usize) -> Result<u8, WireError> {
        if *cursor >= data.len() {
            return Err(WireError::UnexpectedEof);
        }
        let b = data[*cursor];
        *cursor += 1;
        Ok(b)
    }

    fn read_exact<'a>(&self, data: &'a [u8], cursor: &mut usize, n: usize) -> Result<&'a [u8], WireError> {
        let end = cursor.checked_add(n).ok_or(WireError::UnexpectedEof)?;
        if end > data.len() {
            return Err(WireError::UnexpectedEof);
        }
        let slice = &data[*cursor..end];
        *cursor = end;
        Ok(slice)
    }

    fn read_varint(&self, data: &[u8], cursor: &mut usize) -> Result<u64, WireError> {
        let mut result = 0u64;
        let mut shift = 0u32;
        loop {
            let b = self.read_u8(data, cursor)?;
            if shift >= 64 || (shift == 63 && (b & 0x7F) > 1) {
                return Err(WireError::InvalidVarint);
            }
            result |= u64::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }

    fn read_string(&self, data: &[u8], cursor: &mut usize) -> Result<String, WireError> {
        let len_u64 = self.read_varint(data, cursor)?;
        let len = usize::try_from(len_u64).map_err(|_| {
            WireError::MaxStringBytesExceeded(self.limits.max_string_bytes)
        })?;
        if len > self.limits.max_string_bytes {
            return Err(WireError::MaxStringBytesExceeded(
                self.limits.max_string_bytes,
            ));
        }
        let bytes = self.read_exact(data, cursor, len)?;
        let s = std::str::from_utf8(bytes).map_err(|_| WireError::InvalidUtf8)?;
        Ok(s.to_string())
    }

    fn reserve_object(
        &self,
        graph: &mut WireGraph,
        id_table: &mut Vec<WireObjectId>,
        placeholder: WireHeapObject,
    ) -> Result<WireObjectId, WireError> {
        if id_table.len() >= self.limits.max_objects {
            return Err(WireError::MaxObjectsExceeded(self.limits.max_objects));
        }
        let obj_id = graph.alloc(placeholder);
        id_table.push(obj_id);
        Ok(obj_id)
    }

    fn decode_value(
        &self,
        data: &[u8],
        cursor: &mut usize,
        graph: &mut WireGraph,
        id_table: &mut Vec<WireObjectId>,
        depth: usize,
    ) -> Result<WireValue, WireError> {
        if depth > self.limits.max_depth {
            return Err(WireError::MaxDepthExceeded(self.limits.max_depth));
        }
        let tag = self.read_u8(data, cursor)?;
        match tag {
            TAG_UNDEFINED => Ok(WireValue::Undefined),
            TAG_NULL => Ok(WireValue::Null),
            TAG_BOOL_FALSE => Ok(WireValue::Bool(false)),
            TAG_BOOL_TRUE => Ok(WireValue::Bool(true)),
            TAG_INT32 => {
                let b = self.read_exact(data, cursor, 4)?;
                Ok(WireValue::Int32(i32::from_le_bytes([b[0], b[1], b[2], b[3]])))
            }
            TAG_FLOAT64 => {
                let b = self.read_exact(data, cursor, 8)?;
                let bits = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                Ok(WireValue::Float64(f64::from_bits(bits)))
            }
            TAG_BIGINT => {
                let neg_byte = self.read_u8(data, cursor)?;
                if neg_byte > 1 {
                    return Err(WireError::InvalidTag(neg_byte));
                }
                let limb_count_u64 = self.read_varint(data, cursor)?;
                let limb_count = usize::try_from(limb_count_u64).map_err(|_| {
                    WireError::MaxBigIntLimbsExceeded(self.limits.max_bigint_limbs)
                })?;
                if limb_count > self.limits.max_bigint_limbs {
                    return Err(WireError::MaxBigIntLimbsExceeded(
                        self.limits.max_bigint_limbs,
                    ));
                }
                let mut limbs = Vec::with_capacity(limb_count.min(64));
                for _ in 0..limb_count {
                    let b = self.read_exact(data, cursor, 8)?;
                    limbs.push(u64::from_le_bytes([
                        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                    ]));
                }
                Ok(WireValue::BigInt {
                    negative: neg_byte == 1 && !limbs.is_empty(),
                    limbs,
                })
            }
            TAG_STRING => Ok(WireValue::String(self.read_string(data, cursor)?)),
            TAG_DATE => {
                let b = self.read_exact(data, cursor, 8)?;
                let bits = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                Ok(WireValue::Date(f64::from_bits(bits)))
            }
            TAG_REGEXP => {
                let pattern = self.read_string(data, cursor)?;
                let flags = self.read_string(data, cursor)?;
                validate_regexp_flags(&flags)?;
                Ok(WireValue::RegExp { pattern, flags })
            }
            TAG_OBJECT_REF => {
                let wire_id_u64 = self.read_varint(data, cursor)?;
                let wire_id = usize::try_from(wire_id_u64)
                    .map_err(|_| WireError::InvalidObjectRef(u32::MAX))?;
                let obj_id = *id_table
                    .get(wire_id)
                    .ok_or(WireError::InvalidObjectRef(wire_id as u32))?;
                Ok(WireValue::HeapRef(obj_id))
            }
            TAG_OBJECT => {
                let obj_id =
                    self.reserve_object(graph, id_table, WireHeapObject::Object(Vec::new()))?;
                let len = self.read_collection_len(data, cursor)?;
                let mut props = Vec::with_capacity(len.min(64));
                for _ in 0..len {
                    let key = self.read_string(data, cursor)?;
                    let val = self.decode_value(data, cursor, graph, id_table, depth + 1)?;
                    props.push((key, val));
                }
                graph.set_object(obj_id, WireHeapObject::Object(props));
                Ok(WireValue::HeapRef(obj_id))
            }
            TAG_ARRAY => {
                let obj_id =
                    self.reserve_object(graph, id_table, WireHeapObject::Array(Vec::new()))?;
                let len = self.read_collection_len(data, cursor)?;
                let mut elems = Vec::with_capacity(len.min(64));
                for _ in 0..len {
                    if *cursor < data.len() && data[*cursor] == TAG_ARRAY_HOLE {
                        *cursor += 1;
                        elems.push(None);
                    } else {
                        let val = self.decode_value(data, cursor, graph, id_table, depth + 1)?;
                        elems.push(Some(val));
                    }
                }
                graph.set_object(obj_id, WireHeapObject::Array(elems));
                Ok(WireValue::HeapRef(obj_id))
            }
            TAG_MAP => {
                let obj_id =
                    self.reserve_object(graph, id_table, WireHeapObject::Map(Vec::new()))?;
                let len = self.read_collection_len(data, cursor)?;
                let mut entries = Vec::with_capacity(len.min(64));
                for _ in 0..len {
                    let k = self.decode_value(data, cursor, graph, id_table, depth + 1)?;
                    let v = self.decode_value(data, cursor, graph, id_table, depth + 1)?;
                    entries.push((k, v));
                }
                graph.set_object(obj_id, WireHeapObject::Map(entries));
                Ok(WireValue::HeapRef(obj_id))
            }
            TAG_SET => {
                let obj_id =
                    self.reserve_object(graph, id_table, WireHeapObject::Set(Vec::new()))?;
                let len = self.read_collection_len(data, cursor)?;
                let mut items = Vec::with_capacity(len.min(64));
                for _ in 0..len {
                    let item = self.decode_value(data, cursor, graph, id_table, depth + 1)?;
                    items.push(item);
                }
                graph.set_object(obj_id, WireHeapObject::Set(items));
                Ok(WireValue::HeapRef(obj_id))
            }
            TAG_ARRAY_BUFFER => {
                let obj_id = self.reserve_object(
                    graph,
                    id_table,
                    WireHeapObject::ArrayBuffer(Vec::new()),
                )?;
                let len_u64 = self.read_varint(data, cursor)?;
                let len = usize::try_from(len_u64).map_err(|_| {
                    WireError::MaxStringBytesExceeded(self.limits.max_string_bytes)
                })?;
                if len > self.limits.max_string_bytes {
                    return Err(WireError::MaxStringBytesExceeded(
                        self.limits.max_string_bytes,
                    ));
                }
                let bytes = self.read_exact(data, cursor, len)?.to_vec();
                graph.set_object(obj_id, WireHeapObject::ArrayBuffer(bytes));
                Ok(WireValue::HeapRef(obj_id))
            }
            TAG_TYPED_ARRAY => {
                let obj_id = self.reserve_object(
                    graph,
                    id_table,
                    WireHeapObject::ArrayBuffer(Vec::new()),
                )?;
                let kind_byte = self.read_u8(data, cursor)?;
                let kind = WireTypedArrayKind::from_byte(kind_byte)
                    .ok_or(WireError::InvalidTypedArrayKind(kind_byte))?;
                let byte_offset = u32::try_from(self.read_varint(data, cursor)?)
                    .map_err(|_| WireError::InvalidTypedArrayBounds)?;
                let byte_length = u32::try_from(self.read_varint(data, cursor)?)
                    .map_err(|_| WireError::InvalidTypedArrayBounds)?;
                let buf_val = self.decode_value(data, cursor, graph, id_table, depth + 1)?;
                let buffer_id = match buf_val {
                    WireValue::HeapRef(bid) => bid,
                    _ => return Err(WireError::TypedArrayInvalidBuffer(0)),
                };
                let backing_len = match graph.get(buffer_id) {
                    Some(WireHeapObject::ArrayBuffer(b)) => b.len(),
                    _ => return Err(WireError::TypedArrayInvalidBuffer(buffer_id.0)),
                };
                let elem_size = kind.element_size();
                if (byte_offset % elem_size) != 0
                    || (byte_length % elem_size) != 0
                    || (byte_offset as usize).saturating_add(byte_length as usize) > backing_len
                {
                    return Err(WireError::InvalidTypedArrayBounds);
                }
                graph.set_object(
                    obj_id,
                    WireHeapObject::TypedArray {
                        kind,
                        buffer_id,
                        byte_offset,
                        byte_length,
                    },
                );
                Ok(WireValue::HeapRef(obj_id))
            }
            TAG_ERROR => {
                let obj_id = self.reserve_object(
                    graph,
                    id_table,
                    WireHeapObject::Error {
                        kind: WireErrorKind::Error,
                        message: None,
                        stack: None,
                        cause: None,
                    },
                )?;
                let kind_byte = self.read_u8(data, cursor)?;
                let kind = WireErrorKind::from_byte(kind_byte)
                    .ok_or(WireError::InvalidErrorKind(kind_byte))?;
                let flags = self.read_u8(data, cursor)?;
                if (flags & !0x07) != 0 {
                    return Err(WireError::InvalidTag(flags));
                }
                let message = if (flags & 1) != 0 {
                    Some(self.read_string(data, cursor)?)
                } else {
                    None
                };
                let stack = if (flags & 2) != 0 {
                    Some(self.read_string(data, cursor)?)
                } else {
                    None
                };
                let cause = if (flags & 4) != 0 {
                    Some(self.decode_value(data, cursor, graph, id_table, depth + 1)?)
                } else {
                    None
                };
                graph.set_object(
                    obj_id,
                    WireHeapObject::Error {
                        kind,
                        message,
                        stack,
                        cause,
                    },
                );
                Ok(WireValue::HeapRef(obj_id))
            }
            other => Err(WireError::InvalidTag(other)),
        }
    }

    fn read_collection_len(&self, data: &[u8], cursor: &mut usize) -> Result<usize, WireError> {
        let len_u64 = self.read_varint(data, cursor)?;
        let len = usize::try_from(len_u64).map_err(|_| {
            WireError::MaxCollectionLenExceeded(self.limits.max_collection_len)
        })?;
        if len > self.limits.max_collection_len {
            return Err(WireError::MaxCollectionLenExceeded(
                self.limits.max_collection_len,
            ));
        }
        Ok(len)
    }
}


// ============================================================================
// SECTION 5: ES Module Graph Linker & Top-Level `await` Evaluator
// ============================================================================

/// Unique identifier for a registered ES module in `ModuleGraphLinker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ModuleId(pub u32);

impl fmt::Display for ModuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Mod#{}", self.0)
    }
}

/// Unique identifier for an external promise awaited by a top-level `await` step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PromiseId(pub u64);

/// ECMA-262 §16.2.1.5 Cyclic Module Record `[[Status]]` state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuleStatus {
    /// Module has been parsed/registered but not yet linked.
    Unlinked,
    /// Currently on the Tarjan DFS stack during `InnerModuleLinking`.
    Linking,
    /// All imports and exports validated; environment bindings allocated.
    Linked,
    /// Currently on the Tarjan DFS stack during `InnerModuleEvaluation`.
    Evaluating,
    /// Suspended awaiting one or more top-level `await` promises or async dependencies.
    EvaluatingAsync,
    /// Evaluation completed successfully.
    Evaluated,
    /// Evaluation failed with a recorded rejection/throw error.
    EvaluationError,
}

/// Runtime value stored in a module's live environment binding table.
#[derive(Debug, Clone, PartialEq)]
pub enum ModuleValue {
    /// Temporal Dead Zone (binding allocated during linking, not yet initialized).
    Uninitialized,
    /// `undefined`
    Undefined,
    /// Boolean.
    Bool(bool),
    /// 64-bit signed integer.
    Int(i64),
    /// String.
    Str(String),
    /// Module Namespace Exotic Object (`import * as ns from '...'`).
    Namespace(ModuleId),
}

/// Export declaration entry on a `ModuleRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportEntry {
    /// `export let local_name` / `export { local_name as export_name }`.
    Local {
        /// Public exported identifier.
        export_name: String,
        /// Local binding identifier in this module.
        local_name: String,
    },
    /// `export { import_name as export_name } from 'module_request'`.
    Indirect {
        /// Specifier of the re-exported module.
        module_request: String,
        /// Export name in the target module.
        import_name: String,
        /// Public exported name in this module.
        export_name: String,
    },
    /// `export * from 'module_request'`.
    Star {
        /// Specifier of the star-re-exported module.
        module_request: String,
    },
    /// `export * as export_name from 'module_request'`.
    StarAsNamespace {
        /// Specifier of the target module.
        module_request: String,
        /// Public exported namespace name.
        export_name: String,
    },
}

/// Import declaration entry on a `ModuleRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportEntry {
    /// `import { import_name as local_name } from 'module_request'`.
    Named {
        /// Specifier of the imported module.
        module_request: String,
        /// Export name requested from the imported module.
        import_name: String,
        /// Local binding name in this module.
        local_name: String,
    },
    /// `import * as local_name from 'module_request'`.
    Namespace {
        /// Specifier of the imported module.
        module_request: String,
        /// Local namespace binding name.
        local_name: String,
    },
    /// `import 'module_request'` (evaluation-order side-effect dependency only).
    SideEffect {
        /// Specifier of the imported module.
        module_request: String,
    },
}

impl ImportEntry {
    /// Returns the requested module specifier string.
    pub fn module_request(&self) -> &str {
        match self {
            Self::Named { module_request, .. }
            | Self::Namespace { module_request, .. }
            | Self::SideEffect { module_request } => module_request,
        }
    }
}

/// Result of ECMA-262 `ResolveExport(exportName, resolveSet)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportBinding {
    /// Unambiguously resolved to a live binding `(module_id, binding_name)`.
    Resolved {
        /// Owning module that holds the live binding.
        module_id: ModuleId,
        /// Local binding name inside `module_id`.
        binding_name: String,
    },
    /// Resolved to a Module Namespace Exotic Object (`export * as ns from ...`).
    Namespace(ModuleId),
    /// Multiple `export * from` paths provided conflicting bindings for the same name.
    Ambiguous,
    /// Export name does not exist in the module or its re-export graph.
    NotFound,
}

/// Programmable evaluation step executed inside a `ModuleRecord` body.
#[derive(Debug, Clone, PartialEq)]
pub enum ModuleStep {
    /// Initialize or update a local binding (`local_name = value`).
    SetLocal {
        /// Local variable name.
        local_name: String,
        /// Value to assign.
        value: ModuleValue,
    },
    /// Read an imported live binding `import_local` and store it into `target_local`.
    CopyImportToLocal {
        /// Local import binding name in this module.
        import_local: String,
        /// Destination local binding name in this module.
        target_local: String,
    },
    /// Read an imported integer live binding, add `delta`, and store into `target_local`.
    AddImportInt {
        /// Local import binding name.
        import_local: String,
        /// Integer delta to add.
        delta: i64,
        /// Destination local binding name.
        target_local: String,
    },
    /// Suspend module evaluation awaiting `promise_id`, storing the resolved
    /// `ModuleValue` into `result_local` when resumed (top-level `await`).
    AwaitPromise {
        /// Promise ID awaited by this module.
        promise_id: PromiseId,
        /// Local binding that receives the awaited value upon fulfillment.
        result_local: String,
    },
    /// Record a diagnostic trace string into the linker's evaluation trace log.
    Trace(String),
    /// Throw a runtime error, rejecting this module and all dependent ancestors.
    Throw(String),
}

/// Errors produced by `ModuleGraphLinker` during registration, linking, or evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleError {
    /// Requested module specifier could not be resolved.
    ModuleNotFound {
        /// Requesting module specifier (if any).
        referrer: String,
        /// Unresolved target specifier.
        specifier: String,
    },
    /// Unknown `ModuleId`.
    UnknownModuleId(ModuleId),
    /// Duplicate explicit export name declared in the same module.
    DuplicateExport {
        /// Module specifier.
        module: String,
        /// Conflicting export name.
        export_name: String,
    },
    /// Import requested an export name that does not exist.
    UnresolvedExport {
        /// Importing module specifier.
        importer: String,
        /// Target module specifier.
        target: String,
        /// Missing export name.
        export_name: String,
    },
    /// `export * from` caused an ambiguous binding conflict for `export_name`.
    AmbiguousStarExport {
        /// Module specifier where ambiguity was observed.
        module: String,
        /// Ambiguous export name.
        export_name: String,
    },
    /// Attempted to link or evaluate a module in an invalid `ModuleStatus`.
    InvalidStatus {
        /// Module specifier.
        module: String,
        /// Current status.
        status: ModuleStatus,
        /// Expected status description.
        expected: &'static str,
    },
    /// Attempted to read a live binding still in the Temporal Dead Zone.
    TdzAccess {
        /// Owning module specifier.
        module: String,
        /// Uninitialized binding name.
        binding: String,
    },
    /// Runtime error thrown during module evaluation or rejected TLA promise.
    EvaluationRejected {
        /// Originating module specifier.
        module: String,
        /// Error message / rejection reason.
        reason: String,
    },
    /// Attempted to resolve/reject a `PromiseId` that no module is currently awaiting.
    UnknownPromise(PromiseId),
}

impl fmt::Display for ModuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModuleNotFound { referrer, specifier } => {
                write!(f, "module '{}' not found (requested by '{}')", specifier, referrer)
            }
            Self::UnknownModuleId(id) => write!(f, "unknown ModuleId({})", id.0),
            Self::DuplicateExport { module, export_name } => {
                write!(f, "SyntaxError: duplicate export '{}' in '{}'", export_name, module)
            }
            Self::UnresolvedExport {
                importer,
                target,
                export_name,
            } => write!(
                f,
                "SyntaxError: '{}' does not provide an export named '{}' (imported by '{}')",
                target, export_name, importer
            ),
            Self::AmbiguousStarExport { module, export_name } => write!(
                f,
                "SyntaxError: ambiguous star export '{}' in '{}'",
                export_name, module
            ),
            Self::InvalidStatus {
                module,
                status,
                expected,
            } => write!(
                f,
                "module '{}' is in status {:?}, expected {}",
                module, status, expected
            ),
            Self::TdzAccess { module, binding } => write!(
                f,
                "ReferenceError: cannot access '{}' in '{}' before initialization",
                binding, module
            ),
            Self::EvaluationRejected { module, reason } => {
                write!(f, "module '{}' evaluation rejected: {}", module, reason)
            }
            Self::UnknownPromise(pid) => write!(f, "unknown pending PromiseId({})", pid.0),
        }
    }
}

impl std::error::Error for ModuleError {}

/// Complete ES Cyclic Module Record conforming to ECMA-262 §16.2.1.5.
#[derive(Debug, Clone)]
pub struct ModuleRecord {
    /// Assigned module ID.
    pub id: ModuleId,
    /// Canonical module specifier (e.g. `"./app.js"`).
    pub specifier: String,
    /// Current lifecycle status.
    pub status: ModuleStatus,
    /// Ordered list of requested module specifiers (derived from imports & re-exports).
    pub requested_modules: Vec<String>,
    /// Declared import entries.
    pub imports: Vec<ImportEntry>,
    /// Declared export entries.
    pub exports: Vec<ExportEntry>,
    /// Executable evaluation steps.
    pub body: Vec<ModuleStep>,
    /// `true` if `body` contains at least one `ModuleStep::AwaitPromise`.
    pub has_tla: bool,
    /// Live local environment bindings (`local_name -> ModuleValue`).
    pub env: BTreeMap<String, ModuleValue>,
    /// Resolved import bindings (`local_import_name -> ExportBinding`).
    pub resolved_imports: BTreeMap<String, ExportBinding>,
    /// Tarjan DFS discovery index.
    pub dfs_index: Option<u32>,
    /// Tarjan DFS lowlink / ancestor index.
    pub dfs_ancestor_index: Option<u32>,
    /// Root of the SCC cycle during evaluation (`[[CycleRoot]]`).
    pub cycle_root: Option<ModuleId>,
    /// Whether this module is currently evaluating asynchronously (`[[AsyncEvaluation]]`).
    pub async_evaluation: bool,
    /// Monotonic order assigned when async evaluation starts (for deterministic resumption).
    pub async_eval_order: Option<u64>,
    /// Number of unfinished async child dependencies (`[[PendingAsyncDependencies]]`).
    pub pending_async_dependencies: usize,
    /// Async parent modules waiting for this module to finish (`[[AsyncParentModules]]`).
    pub async_parent_modules: Vec<ModuleId>,
    /// Instruction pointer inside `body` for resuming after `AwaitPromise`.
    pub next_step_pc: usize,
    /// Local variable waiting for the currently awaited promise value.
    pub awaiting_promise: Option<(PromiseId, String)>,
    /// Recorded evaluation error if `status == ModuleStatus::EvaluationError`.
    pub evaluation_error: Option<ModuleError>,
}

impl ModuleRecord {
    /// Creates a new unlinked `ModuleRecord`.
    pub fn new(id: ModuleId, specifier: impl Into<String>) -> Self {
        Self {
            id,
            specifier: specifier.into(),
            status: ModuleStatus::Unlinked,
            requested_modules: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
            body: Vec::new(),
            has_tla: false,
            env: BTreeMap::new(),
            resolved_imports: BTreeMap::new(),
            dfs_index: None,
            dfs_ancestor_index: None,
            cycle_root: None,
            async_evaluation: false,
            async_eval_order: None,
            pending_async_dependencies: 0,
            async_parent_modules: Vec::new(),
            next_step_pc: 0,
            awaiting_promise: None,
            evaluation_error: None,
        }
    }

    /// Adds an import entry and registers its `module_request` in dependency order.
    pub fn add_import(&mut self, entry: ImportEntry) {
        let req = entry.module_request().to_string();
        if !self.requested_modules.contains(&req) {
            self.requested_modules.push(req);
        }
        self.imports.push(entry);
    }

    /// Adds an export entry and registers any re-export `module_request`.
    pub fn add_export(&mut self, entry: ExportEntry) {
        match &entry {
            ExportEntry::Indirect { module_request, .. }
            | ExportEntry::Star { module_request }
            | ExportEntry::StarAsNamespace { module_request, .. } => {
                if !self.requested_modules.contains(module_request) {
                    self.requested_modules.push(module_request.clone());
                }
            }
            ExportEntry::Local { .. } => {}
        }
        self.exports.push(entry);
    }

    /// Appends an executable step to the module body, updating `has_tla`.
    pub fn add_step(&mut self, step: ModuleStep) {
        if matches!(step, ModuleStep::AwaitPromise { .. }) {
            self.has_tla = true;
        }
        self.body.push(step);
    }
}

/// High-level completion state of `ModuleGraphLinker::evaluate` or promise settlement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalCompletion {
    /// Root module and all dependencies evaluated synchronously or asynchronously.
    Fulfilled,
    /// Root module is suspended awaiting one or more top-level `await` promises.
    Pending {
        /// Currently suspended `PromiseId`s across the graph.
        pending_promises: Vec<PromiseId>,
    },
    /// Evaluation failed and deterministically propagated to the root module.
    Rejected(ModuleError),
}

/// Structured result of evaluating a module graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleEvalResult {
    /// Root module that was evaluated.
    pub root_module: ModuleId,
    /// Completion state (`Fulfilled`, `Pending`, or `Rejected`).
    pub completion: EvalCompletion,
    /// Strongly connected components discovered during linking/evaluation.
    pub sccs: Vec<Vec<ModuleId>>,
    /// Chronological execution trace emitted by `ModuleStep::Trace`.
    pub execution_trace: Vec<String>,
    /// Modules currently in `ModuleStatus::Evaluated`.
    pub evaluated_modules: Vec<ModuleId>,
}

/// ES Module Graph Linker and Top-Level `await` Evaluator implementing:
/// - Tarjan SCC cyclic module linking (`link`),
/// - Cycle-safe live export/re-export resolution with ambiguous `export *` detection,
/// - Async DFS evaluation (`evaluate`, `resolve_promise`, `reject_promise`),
/// - Deterministic rejection propagation across async parent graphs.
#[derive(Debug, Clone, Default)]
pub struct ModuleGraphLinker {
    next_id: u32,
    next_async_order: u64,
    modules: BTreeMap<ModuleId, ModuleRecord>,
    specifier_to_id: HashMap<String, ModuleId>,
    pending_promises: BTreeMap<PromiseId, Vec<ModuleId>>,
    execution_trace: Vec<String>,
    last_sccs: Vec<Vec<ModuleId>>,
}

impl ModuleGraphLinker {
    /// Creates an empty `ModuleGraphLinker`.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            next_async_order: 1,
            modules: BTreeMap::new(),
            specifier_to_id: HashMap::new(),
            pending_promises: BTreeMap::new(),
            execution_trace: Vec::new(),
            last_sccs: Vec::new(),
        }
    }

    /// Registers a new `ModuleRecord` via a builder closure and returns its `ModuleId`.
    pub fn register_module<F>(&mut self, specifier: impl Into<String>, configure: F) -> ModuleId
    where
        F: FnOnce(&mut ModuleRecord),
    {
        let spec = specifier.into();
        let id = ModuleId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let mut record = ModuleRecord::new(id, spec.clone());
        configure(&mut record);
        self.specifier_to_id.insert(spec, id);
        self.modules.insert(id, record);
        id
    }

    /// Looks up a `ModuleId` by specifier.
    pub fn get_id(&self, specifier: &str) -> Option<ModuleId> {
        self.specifier_to_id.get(specifier).copied()
    }

    /// Looks up a `ModuleRecord` by `ModuleId`.
    pub fn get_module(&self, id: ModuleId) -> Option<&ModuleRecord> {
        self.modules.get(&id)
    }

    /// Returns the accumulated execution trace log.
    pub fn execution_trace(&self) -> &[String] {
        &self.execution_trace
    }

    /// Resolves a specifier requested by `referrer_id`.
    fn resolve_imported_module(
        &self,
        referrer_id: ModuleId,
        specifier: &str,
    ) -> Result<ModuleId, ModuleError> {
        if let Some(&id) = self.specifier_to_id.get(specifier) {
            return Ok(id);
        }
        let referrer = self
            .modules
            .get(&referrer_id)
            .map_or_else(|| format!("{}", referrer_id), |m| m.specifier.clone());
        Err(ModuleError::ModuleNotFound {
            referrer,
            specifier: specifier.to_string(),
        })
    }

    /// Implements ECMA-262 §16.2.1.6.3 `ResolveExport(exportName, resolveSet)`.
    pub fn resolve_export(
        &self,
        module_id: ModuleId,
        export_name: &str,
    ) -> Result<ExportBinding, ModuleError> {
        let mut resolve_set: HashSet<(ModuleId, String)> = HashSet::new();
        self.resolve_export_inner(module_id, export_name, &mut resolve_set)
    }

    fn resolve_export_inner(
        &self,
        module_id: ModuleId,
        export_name: &str,
        resolve_set: &mut HashSet<(ModuleId, String)>,
    ) -> Result<ExportBinding, ModuleError> {
        let key = (module_id, export_name.to_string());
        if resolve_set.contains(&key) {
            // Circular re-export request: return NotFound per ECMA-262 step 2.b.
            return Ok(ExportBinding::NotFound);
        }
        resolve_set.insert(key);

        let record = self
            .modules
            .get(&module_id)
            .ok_or(ModuleError::UnknownModuleId(module_id))?;

        // 1. Check local exports.
        for entry in &record.exports {
            if let ExportEntry::Local {
                export_name: en,
                local_name,
            } = entry
                && en == export_name
            {
                return Ok(ExportBinding::Resolved {
                    module_id,
                    binding_name: local_name.clone(),
                });
            }
        }

        // 2. Check indirect explicit exports and `export * as ns`.
        for entry in &record.exports {
            match entry {
                ExportEntry::Indirect {
                    module_request,
                    import_name,
                    export_name: en,
                } if en == export_name => {
                    let target_id = self.resolve_imported_module(module_id, module_request)?;
                    return self.resolve_export_inner(target_id, import_name, resolve_set);
                }
                ExportEntry::StarAsNamespace {
                    module_request,
                    export_name: en,
                } if en == export_name => {
                    let target_id = self.resolve_imported_module(module_id, module_request)?;
                    return Ok(ExportBinding::Namespace(target_id));
                }
                _ => {}
            }
        }

        // 3. Per ECMA-262, `export * from` never re-exports `"default"`.
        if export_name == "default" {
            return Ok(ExportBinding::NotFound);
        }

        // 4. Search `export * from` entries and detect ambiguous bindings.
        let mut star_resolution: Option<ExportBinding> = None;
        for entry in &record.exports {
            if let ExportEntry::Star { module_request } = entry {
                let target_id = self.resolve_imported_module(module_id, module_request)?;
                let res = self.resolve_export_inner(target_id, export_name, resolve_set)?;
                match res {
                    ExportBinding::Ambiguous => return Ok(ExportBinding::Ambiguous),
                    ExportBinding::NotFound => {}
                    binding => match &star_resolution {
                        None => star_resolution = Some(binding),
                        Some(existing) if existing == &binding => {
                            // Diamond re-export resolving to the exact same binding is valid!
                        }
                        Some(_) => return Ok(ExportBinding::Ambiguous),
                    },
                }
            }
        }

        Ok(star_resolution.unwrap_or(ExportBinding::NotFound))
    }

    /// Reads the current live value of an exported binding from `module_id`.
    pub fn read_live_export(
        &self,
        module_id: ModuleId,
        export_name: &str,
    ) -> Result<ModuleValue, ModuleError> {
        match self.resolve_export(module_id, export_name)? {
            ExportBinding::Resolved {
                module_id: owner_id,
                binding_name,
            } => self.read_local_binding(owner_id, &binding_name),
            ExportBinding::Namespace(ns_mod) => Ok(ModuleValue::Namespace(ns_mod)),
            ExportBinding::Ambiguous => {
                let module = self
                    .modules
                    .get(&module_id)
                    .map_or_else(|| format!("{}", module_id), |m| m.specifier.clone());
                Err(ModuleError::AmbiguousStarExport {
                    module,
                    export_name: export_name.to_string(),
                })
            }
            ExportBinding::NotFound => {
                let target = self
                    .modules
                    .get(&module_id)
                    .map_or_else(|| format!("{}", module_id), |m| m.specifier.clone());
                Err(ModuleError::UnresolvedExport {
                    importer: target.clone(),
                    target,
                    export_name: export_name.to_string(),
                })
            }
        }
    }

    /// Reads a local binding from `module_id`, raising `TdzAccess` if still uninitialized.
    pub fn read_local_binding(
        &self,
        module_id: ModuleId,
        binding_name: &str,
    ) -> Result<ModuleValue, ModuleError> {
        let record = self
            .modules
            .get(&module_id)
            .ok_or(ModuleError::UnknownModuleId(module_id))?;
        match record.env.get(binding_name) {
            Some(ModuleValue::Uninitialized) => Err(ModuleError::TdzAccess {
                module: record.specifier.clone(),
                binding: binding_name.to_string(),
            }),
            Some(v) => Ok(v.clone()),
            None => Ok(ModuleValue::Undefined),
        }
    }

    /// Lists all unambiguous exported names of `module_id` (used for Module
    /// Namespace Exotic Objects `import * as ns`).
    pub fn get_exported_names(&self, module_id: ModuleId) -> Result<Vec<String>, ModuleError> {
        let mut visited = HashSet::new();
        let mut names = BTreeSet::new();
        self.collect_exported_names(module_id, &mut visited, &mut names)?;
        let mut valid = Vec::new();
        for name in names {
            if matches!(
                self.resolve_export(module_id, &name)?,
                ExportBinding::Resolved { .. } | ExportBinding::Namespace(_)
            ) {
                valid.push(name);
            }
        }
        Ok(valid)
    }

    fn collect_exported_names(
        &self,
        module_id: ModuleId,
        visited: &mut HashSet<ModuleId>,
        names: &mut BTreeSet<String>,
    ) -> Result<(), ModuleError> {
        if !visited.insert(module_id) {
            return Ok(());
        }
        let record = self
            .modules
            .get(&module_id)
            .ok_or(ModuleError::UnknownModuleId(module_id))?;
        for entry in &record.exports {
            match entry {
                ExportEntry::Local { export_name, .. }
                | ExportEntry::Indirect { export_name, .. }
                | ExportEntry::StarAsNamespace { export_name, .. } => {
                    names.insert(export_name.clone());
                }
                ExportEntry::Star { module_request } => {
                    let target_id = self.resolve_imported_module(module_id, module_request)?;
                    let mut star_names = BTreeSet::new();
                    self.collect_exported_names(target_id, visited, &mut star_names)?;
                    for n in star_names {
                        if n != "default" {
                            names.insert(n);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Links the module graph rooted at `root_id` using Tarjan SCC DFS
    /// (`InnerModuleLinking`), validating all exports/imports and allocating
    /// live environment bindings.
    ///
    /// Returns the discovered strongly connected components (in topological
    /// post-order) on success, or rolls back all `Linking` modules to `Unlinked`
    /// on error.
    pub fn link(&mut self, root_id: ModuleId) -> Result<Vec<Vec<ModuleId>>, ModuleError> {
        if !self.modules.contains_key(&root_id) {
            return Err(ModuleError::UnknownModuleId(root_id));
        }
        let mut stack: Vec<ModuleId> = Vec::new();
        let mut sccs: Vec<Vec<ModuleId>> = Vec::new();
        let mut index: u32 = 0;

        let res = self.inner_module_linking(root_id, &mut stack, &mut index, &mut sccs);
        if let Err(err) = res {
            // Rollback any module left in `Linking` back to `Unlinked`.
            for m in self.modules.values_mut() {
                if m.status == ModuleStatus::Linking {
                    m.status = ModuleStatus::Unlinked;
                    m.dfs_index = None;
                    m.dfs_ancestor_index = None;
                    m.resolved_imports.clear();
                    m.env.clear();
                }
            }
            return Err(err);
        }
        self.last_sccs = sccs.clone();
        Ok(sccs)
    }

    fn inner_module_linking(
        &mut self,
        module_id: ModuleId,
        stack: &mut Vec<ModuleId>,
        index: &mut u32,
        sccs: &mut Vec<Vec<ModuleId>>,
    ) -> Result<u32, ModuleError> {
        let status = self
            .modules
            .get(&module_id)
            .ok_or(ModuleError::UnknownModuleId(module_id))?
            .status;

        match status {
            ModuleStatus::Linking
            | ModuleStatus::Linked
            | ModuleStatus::EvaluatingAsync
            | ModuleStatus::Evaluated => {
                return Ok(*index);
            }
            ModuleStatus::Evaluating | ModuleStatus::EvaluationError => {
                let spec = self.modules[&module_id].specifier.clone();
                return Err(ModuleError::InvalidStatus {
                    module: spec,
                    status,
                    expected: "Unlinked or Linked",
                });
            }
            ModuleStatus::Unlinked => {}
        }

        // Validate no duplicate explicit export names on this module.
        {
            let record = &self.modules[&module_id];
            let mut explicit_names = HashSet::new();
            for entry in &record.exports {
                let maybe_name = match entry {
                    ExportEntry::Local { export_name, .. }
                    | ExportEntry::Indirect { export_name, .. }
                    | ExportEntry::StarAsNamespace { export_name, .. } => Some(export_name),
                    ExportEntry::Star { .. } => None,
                };
                if let Some(name) = maybe_name
                    && !explicit_names.insert(name.as_str())
                {
                    return Err(ModuleError::DuplicateExport {
                        module: record.specifier.clone(),
                        export_name: name.clone(),
                    });
                }
            }
        }

        let my_index = *index;
        *index += 1;
        {
            let record = self
                .modules
                .get_mut(&module_id)
                .ok_or(ModuleError::UnknownModuleId(module_id))?;
            record.status = ModuleStatus::Linking;
            record.dfs_index = Some(my_index);
            record.dfs_ancestor_index = Some(my_index);
        }
        stack.push(module_id);

        let requested = self.modules[&module_id].requested_modules.clone();
        for req in &requested {
            let dep_id = self.resolve_imported_module(module_id, req)?;
            self.inner_module_linking(dep_id, stack, index, sccs)?;
            let dep_status = self.modules[&dep_id].status;
            if dep_status == ModuleStatus::Linking {
                let dep_anc = self.modules[&dep_id].dfs_ancestor_index.unwrap_or(u32::MAX);
                let cur_anc = self.modules[&module_id]
                    .dfs_ancestor_index
                    .unwrap_or(u32::MAX);
                if dep_anc < cur_anc {
                    self.modules
                        .get_mut(&module_id)
                        .ok_or(ModuleError::UnknownModuleId(module_id))?
                        .dfs_ancestor_index = Some(dep_anc);
                }
            }
        }

        // Initialize environment: validate all imports and allocate TDZ local slots.
        self.initialize_module_environment(module_id)?;

        // Check if this module is the root of a Tarjan SCC.
        let (dfs_i, dfs_a) = {
            let m = &self.modules[&module_id];
            (m.dfs_index, m.dfs_ancestor_index)
        };
        if dfs_i == dfs_a {
            let mut scc = Vec::new();
            while let Some(popped) = stack.pop() {
                let m = self
                    .modules
                    .get_mut(&popped)
                    .ok_or(ModuleError::UnknownModuleId(popped))?;
                m.status = ModuleStatus::Linked;
                scc.push(popped);
                if popped == module_id {
                    break;
                }
            }
            sccs.push(scc);
        }

        Ok(*index)
    }

    fn initialize_module_environment(&mut self, module_id: ModuleId) -> Result<(), ModuleError> {
        let (specifier, imports, exports) = {
            let m = self
                .modules
                .get(&module_id)
                .ok_or(ModuleError::UnknownModuleId(module_id))?;
            (m.specifier.clone(), m.imports.clone(), m.exports.clone())
        };

        // Validate all indirect re-exports resolve unambiguously.
        for exp in &exports {
            if let ExportEntry::Indirect {
                module_request,
                import_name,
                ..
            } = exp
            {
                let dep_id = self.resolve_imported_module(module_id, module_request)?;
                match self.resolve_export(dep_id, import_name)? {
                    ExportBinding::Resolved { .. } | ExportBinding::Namespace(_) => {}
                    ExportBinding::Ambiguous => {
                        return Err(ModuleError::AmbiguousStarExport {
                            module: module_request.clone(),
                            export_name: import_name.clone(),
                        });
                    }
                    ExportBinding::NotFound => {
                        return Err(ModuleError::UnresolvedExport {
                            importer: specifier,
                            target: module_request.clone(),
                            export_name: import_name.clone(),
                        });
                    }
                }
            }
        }

        // Resolve every import entry to a live ExportBinding.
        let mut resolved_imports = BTreeMap::new();
        for imp in &imports {
            match imp {
                ImportEntry::Named {
                    module_request,
                    import_name,
                    local_name,
                } => {
                    let dep_id = self.resolve_imported_module(module_id, module_request)?;
                    match self.resolve_export(dep_id, import_name)? {
                        binding @ (ExportBinding::Resolved { .. }
                        | ExportBinding::Namespace(_)) => {
                            resolved_imports.insert(local_name.clone(), binding);
                        }
                        ExportBinding::Ambiguous => {
                            return Err(ModuleError::AmbiguousStarExport {
                                module: module_request.clone(),
                                export_name: import_name.clone(),
                            });
                        }
                        ExportBinding::NotFound => {
                            return Err(ModuleError::UnresolvedExport {
                                importer: specifier,
                                target: module_request.clone(),
                                export_name: import_name.clone(),
                            });
                        }
                    }
                }
                ImportEntry::Namespace {
                    module_request,
                    local_name,
                } => {
                    let dep_id = self.resolve_imported_module(module_id, module_request)?;
                    resolved_imports.insert(local_name.clone(), ExportBinding::Namespace(dep_id));
                }
                ImportEntry::SideEffect { .. } => {}
            }
        }

        // Pre-populate local export slots with `ModuleValue::Uninitialized` (TDZ).
        let record = self
            .modules
            .get_mut(&module_id)
            .ok_or(ModuleError::UnknownModuleId(module_id))?;
        record.resolved_imports = resolved_imports;
        for exp in &exports {
            if let ExportEntry::Local { local_name, .. } = exp {
                record
                    .env
                    .entry(local_name.clone())
                    .or_insert(ModuleValue::Uninitialized);
            }
        }
        Ok(())
    }

    /// Evaluates a linked module graph rooted at `root_id`, supporting cyclic
    /// dependencies and top-level `await` (ECMA-262 §16.2.1.5.3).
    pub fn evaluate(&mut self, root_id: ModuleId) -> Result<ModuleEvalResult, ModuleError> {
        let status = self
            .modules
            .get(&root_id)
            .ok_or(ModuleError::UnknownModuleId(root_id))?
            .status;

        if status == ModuleStatus::EvaluationError {
            let err = self.modules[&root_id]
                .evaluation_error
                .clone()
                .unwrap_or_else(|| ModuleError::EvaluationRejected {
                    module: self.modules[&root_id].specifier.clone(),
                    reason: "previous evaluation failed".to_string(),
                });
            return Ok(self.build_eval_result(root_id, EvalCompletion::Rejected(err)));
        }
        if status == ModuleStatus::Evaluated {
            return Ok(self.build_eval_result(root_id, EvalCompletion::Fulfilled));
        }
        if status == ModuleStatus::EvaluatingAsync {
            return Ok(self.build_eval_result(
                root_id,
                EvalCompletion::Pending {
                    pending_promises: self.pending_promises.keys().copied().collect(),
                },
            ));
        }
        if status != ModuleStatus::Linked {
            let spec = self.modules[&root_id].specifier.clone();
            return Err(ModuleError::InvalidStatus {
                module: spec,
                status,
                expected: "Linked",
            });
        }

        let mut stack: Vec<ModuleId> = Vec::new();
        let mut index: u32 = 0;

        if let Err(err) = self.inner_module_evaluation(root_id, &mut stack, &mut index) {
            // Mark any remaining modules on the DFS stack as EvaluationError.
            for popped in stack {
                if let Some(m) = self.modules.get_mut(&popped) {
                    m.status = ModuleStatus::EvaluationError;
                    m.evaluation_error = Some(err.clone());
                }
            }
            if let Some(root) = self.modules.get_mut(&root_id) {
                root.status = ModuleStatus::EvaluationError;
                root.evaluation_error = Some(err.clone());
            }
            return Ok(self.build_eval_result(root_id, EvalCompletion::Rejected(err)));
        }

        let root_status = self.modules[&root_id].status;
        let completion = match root_status {
            ModuleStatus::Evaluated => EvalCompletion::Fulfilled,
            ModuleStatus::EvaluatingAsync => EvalCompletion::Pending {
                pending_promises: self.pending_promises.keys().copied().collect(),
            },
            ModuleStatus::EvaluationError => {
                let err = self.modules[&root_id]
                    .evaluation_error
                    .clone()
                    .unwrap_or_else(|| ModuleError::EvaluationRejected {
                        module: self.modules[&root_id].specifier.clone(),
                        reason: "evaluation error".to_string(),
                    });
                EvalCompletion::Rejected(err)
            }
            _ => EvalCompletion::Pending {
                pending_promises: self.pending_promises.keys().copied().collect(),
            },
        };

        Ok(self.build_eval_result(root_id, completion))
    }

    fn inner_module_evaluation(
        &mut self,
        module_id: ModuleId,
        stack: &mut Vec<ModuleId>,
        index: &mut u32,
    ) -> Result<u32, ModuleError> {
        let status = self
            .modules
            .get(&module_id)
            .ok_or(ModuleError::UnknownModuleId(module_id))?
            .status;

        match status {
            ModuleStatus::Evaluated => return Ok(*index),
            ModuleStatus::EvaluationError => {
                let err = self.modules[&module_id]
                    .evaluation_error
                    .clone()
                    .unwrap_or_else(|| ModuleError::EvaluationRejected {
                        module: self.modules[&module_id].specifier.clone(),
                        reason: "module previously failed".to_string(),
                    });
                return Err(err);
            }
            ModuleStatus::Evaluating | ModuleStatus::EvaluatingAsync => {
                return Ok(*index);
            }
            ModuleStatus::Linked => {}
            other => {
                let spec = self.modules[&module_id].specifier.clone();
                return Err(ModuleError::InvalidStatus {
                    module: spec,
                    status: other,
                    expected: "Linked",
                });
            }
        }

        let my_index = *index;
        *index += 1;
        {
            let m = self
                .modules
                .get_mut(&module_id)
                .ok_or(ModuleError::UnknownModuleId(module_id))?;
            m.status = ModuleStatus::Evaluating;
            m.dfs_index = Some(my_index);
            m.dfs_ancestor_index = Some(my_index);
            m.pending_async_dependencies = 0;
        }
        stack.push(module_id);

        let requested = self.modules[&module_id].requested_modules.clone();
        for req in &requested {
            let mut dep_id = self.resolve_imported_module(module_id, req)?;
            self.inner_module_evaluation(dep_id, stack, index)?;

            let dep_status = self.modules[&dep_id].status;
            if dep_status == ModuleStatus::Evaluating {
                let dep_anc = self.modules[&dep_id].dfs_ancestor_index.unwrap_or(u32::MAX);
                let cur_anc = self.modules[&module_id]
                    .dfs_ancestor_index
                    .unwrap_or(u32::MAX);
                if dep_anc < cur_anc {
                    self.modules
                        .get_mut(&module_id)
                        .ok_or(ModuleError::UnknownModuleId(module_id))?
                        .dfs_ancestor_index = Some(dep_anc);
                }
            } else {
                // Follow cycle_root for already-popped async cycles.
                if let Some(cr) = self.modules[&dep_id].cycle_root {
                    dep_id = cr;
                }
                let cr_status = self.modules[&dep_id].status;
                if cr_status == ModuleStatus::EvaluationError {
                    let err = self.modules[&dep_id]
                        .evaluation_error
                        .clone()
                        .unwrap_or_else(|| ModuleError::EvaluationRejected {
                            module: self.modules[&dep_id].specifier.clone(),
                            reason: "dependency evaluation rejected".to_string(),
                        });
                    return Err(err);
                }
            }

            if self.modules[&dep_id].async_evaluation {
                let parent_mod = self
                    .modules
                    .get_mut(&module_id)
                    .ok_or(ModuleError::UnknownModuleId(module_id))?;
                parent_mod.pending_async_dependencies += 1;
                let dep_mod = self
                    .modules
                    .get_mut(&dep_id)
                    .ok_or(ModuleError::UnknownModuleId(dep_id))?;
                if !dep_mod.async_parent_modules.contains(&module_id) {
                    dep_mod.async_parent_modules.push(module_id);
                }
            }
        }

        let (has_tla, pending_deps) = {
            let m = &self.modules[&module_id];
            (m.has_tla, m.pending_async_dependencies)
        };

        if pending_deps > 0 || has_tla {
            let order = self.next_async_order;
            self.next_async_order = self.next_async_order.saturating_add(1);
            {
                let m = self
                    .modules
                    .get_mut(&module_id)
                    .ok_or(ModuleError::UnknownModuleId(module_id))?;
                m.async_evaluation = true;
                m.async_eval_order = Some(order);
            }
            if pending_deps == 0 {
                // Ready to start executing up to its first `AwaitPromise`.
                self.execute_module_body(module_id)?;
            }
        } else {
            // Synchronous module execution.
            self.execute_module_body(module_id)?;
        }

        // Complete Tarjan SCC if `dfs_index == dfs_ancestor_index`.
        let (dfs_i, dfs_a) = {
            let m = &self.modules[&module_id];
            (m.dfs_index, m.dfs_ancestor_index)
        };
        if dfs_i == dfs_a {
            let mut scc_members = Vec::new();
            while let Some(popped) = stack.pop() {
                scc_members.push(popped);
                if popped == module_id {
                    break;
                }
            }
            for &member_id in &scc_members {
                let m = self
                    .modules
                    .get_mut(&member_id)
                    .ok_or(ModuleError::UnknownModuleId(member_id))?;
                m.cycle_root = Some(module_id);
                if m.status != ModuleStatus::EvaluationError {
                    if m.async_evaluation {
                        m.status = ModuleStatus::EvaluatingAsync;
                    } else {
                        m.status = ModuleStatus::Evaluated;
                    }
                }
            }
        }

        Ok(*index)
    }

    /// Executes `module_id`'s body steps starting at `next_step_pc`.
    ///
    /// Returns `Ok(true)` if the module finished all steps, `Ok(false)` if it
    /// suspended on a top-level `await`, or `Err(e)` if it threw.
    fn execute_module_body(&mut self, module_id: ModuleId) -> Result<bool, ModuleError> {
        loop {
            let (pc, step_opt, spec) = {
                let m = self
                    .modules
                    .get(&module_id)
                    .ok_or(ModuleError::UnknownModuleId(module_id))?;
                (
                    m.next_step_pc,
                    m.body.get(m.next_step_pc).cloned(),
                    m.specifier.clone(),
                )
            };

            let Some(step) = step_opt else {
                // Finished all body steps.
                return Ok(true);
            };

            // Advance PC before executing step.
            self.modules
                .get_mut(&module_id)
                .ok_or(ModuleError::UnknownModuleId(module_id))?
                .next_step_pc = pc + 1;

            match step {
                ModuleStep::SetLocal { local_name, value } => {
                    self.modules
                        .get_mut(&module_id)
                        .ok_or(ModuleError::UnknownModuleId(module_id))?
                        .env
                        .insert(local_name, value);
                }
                ModuleStep::CopyImportToLocal {
                    import_local,
                    target_local,
                } => {
                    let val = self.read_imported_local(module_id, &import_local)?;
                    self.modules
                        .get_mut(&module_id)
                        .ok_or(ModuleError::UnknownModuleId(module_id))?
                        .env
                        .insert(target_local, val);
                }
                ModuleStep::AddImportInt {
                    import_local,
                    delta,
                    target_local,
                } => {
                    let val = self.read_imported_local(module_id, &import_local)?;
                    let base = match val {
                        ModuleValue::Int(i) => i,
                        _ => 0,
                    };
                    self.modules
                        .get_mut(&module_id)
                        .ok_or(ModuleError::UnknownModuleId(module_id))?
                        .env
                        .insert(target_local, ModuleValue::Int(base.wrapping_add(delta)));
                }
                ModuleStep::AwaitPromise {
                    promise_id,
                    result_local,
                } => {
                    let m = self
                        .modules
                        .get_mut(&module_id)
                        .ok_or(ModuleError::UnknownModuleId(module_id))?;
                    m.awaiting_promise = Some((promise_id, result_local));
                    m.async_evaluation = true;
                    self.pending_promises
                        .entry(promise_id)
                        .or_default()
                        .push(module_id);
                    return Ok(false);
                }
                ModuleStep::Trace(msg) => {
                    self.execution_trace.push(msg);
                }
                ModuleStep::Throw(reason) => {
                    let err = ModuleError::EvaluationRejected {
                        module: spec,
                        reason,
                    };
                    let m = self
                        .modules
                        .get_mut(&module_id)
                        .ok_or(ModuleError::UnknownModuleId(module_id))?;
                    m.status = ModuleStatus::EvaluationError;
                    m.evaluation_error = Some(err.clone());
                    return Err(err);
                }
            }
        }
    }

    fn read_imported_local(
        &self,
        module_id: ModuleId,
        import_local: &str,
    ) -> Result<ModuleValue, ModuleError> {
        let binding = self
            .modules
            .get(&module_id)
            .ok_or(ModuleError::UnknownModuleId(module_id))?
            .resolved_imports
            .get(import_local)
            .cloned();
        match binding {
            Some(ExportBinding::Resolved {
                module_id: owner_id,
                binding_name,
            }) => self.read_local_binding(owner_id, &binding_name),
            Some(ExportBinding::Namespace(ns_id)) => Ok(ModuleValue::Namespace(ns_id)),
            _ => self.read_local_binding(module_id, import_local),
        }
    }

    /// Settles a pending top-level `await` promise with `value`, resuming all
    /// awaiting modules and deterministically unblocking their `async_parent_modules`
    /// sorted by `async_eval_order` (ECMA-262 `AsyncModuleExecutionFulfilled`).
    pub fn resolve_promise(
        &mut self,
        root_id: ModuleId,
        promise_id: PromiseId,
        value: ModuleValue,
    ) -> Result<ModuleEvalResult, ModuleError> {
        let waiters = self
            .pending_promises
            .remove(&promise_id)
            .ok_or(ModuleError::UnknownPromise(promise_id))?;

        for waiter_id in waiters {
            if self.modules[&waiter_id].status == ModuleStatus::EvaluationError {
                continue;
            }
            let awaiting = self
                .modules
                .get_mut(&waiter_id)
                .ok_or(ModuleError::UnknownModuleId(waiter_id))?
                .awaiting_promise
                .take();
            if let Some((pid, result_local)) = awaiting
                && pid == promise_id
            {
                self.modules
                    .get_mut(&waiter_id)
                    .ok_or(ModuleError::UnknownModuleId(waiter_id))?
                    .env
                    .insert(result_local, value.clone());
            }

            match self.execute_module_body(waiter_id) {
                Ok(true) => {
                    self.async_module_execution_fulfilled(waiter_id);
                }
                Ok(false) => {
                    // Suspended on another `AwaitPromise`.
                }
                Err(err) => {
                    self.async_module_execution_rejected(waiter_id, err);
                }
            }
        }

        let completion = match self.modules[&root_id].status {
            ModuleStatus::Evaluated => EvalCompletion::Fulfilled,
            ModuleStatus::EvaluationError => {
                let err = self.modules[&root_id]
                    .evaluation_error
                    .clone()
                    .unwrap_or_else(|| ModuleError::EvaluationRejected {
                        module: self.modules[&root_id].specifier.clone(),
                        reason: "async evaluation rejected".to_string(),
                    });
                EvalCompletion::Rejected(err)
            }
            _ => EvalCompletion::Pending {
                pending_promises: self.pending_promises.keys().copied().collect(),
            },
        };
        Ok(self.build_eval_result(root_id, completion))
    }

    /// Rejects a pending top-level `await` promise with `reason` and
    /// deterministically propagates the rejection to all awaiting modules and
    /// their transitive `async_parent_modules` (ECMA-262 `AsyncModuleExecutionRejected`).
    pub fn reject_promise(
        &mut self,
        root_id: ModuleId,
        promise_id: PromiseId,
        reason: impl Into<String>,
    ) -> Result<ModuleEvalResult, ModuleError> {
        let waiters = self
            .pending_promises
            .remove(&promise_id)
            .ok_or(ModuleError::UnknownPromise(promise_id))?;
        let reason_str = reason.into();

        for waiter_id in waiters {
            if self.modules[&waiter_id].status == ModuleStatus::EvaluationError {
                continue;
            }
            self.modules
                .get_mut(&waiter_id)
                .ok_or(ModuleError::UnknownModuleId(waiter_id))?
                .awaiting_promise = None;
            let err = ModuleError::EvaluationRejected {
                module: self.modules[&waiter_id].specifier.clone(),
                reason: reason_str.clone(),
            };
            self.async_module_execution_rejected(waiter_id, err);
        }

        let completion = match self.modules[&root_id].status {
            ModuleStatus::EvaluationError => {
                let err = self.modules[&root_id]
                    .evaluation_error
                    .clone()
                    .unwrap_or_else(|| ModuleError::EvaluationRejected {
                        module: self.modules[&root_id].specifier.clone(),
                        reason: reason_str,
                    });
                EvalCompletion::Rejected(err)
            }
            ModuleStatus::Evaluated => EvalCompletion::Fulfilled,
            _ => EvalCompletion::Pending {
                pending_promises: self.pending_promises.keys().copied().collect(),
            },
        };
        Ok(self.build_eval_result(root_id, completion))
    }

    fn async_module_execution_fulfilled(&mut self, module_id: ModuleId) {
        if self.modules[&module_id].status == ModuleStatus::Evaluated
            || self.modules[&module_id].status == ModuleStatus::EvaluationError
        {
            return;
        }
        {
            let m = match self.modules.get_mut(&module_id) {
                Some(m) => m,
                None => return,
            };
            m.async_evaluation = false;
            m.status = ModuleStatus::Evaluated;
        }

        // Gather available ancestors sorted by `async_eval_order`.
        let mut exec_list: Vec<ModuleId> = Vec::new();
        self.gather_available_ancestors(module_id, &mut exec_list);
        exec_list.sort_by_key(|id| self.modules[id].async_eval_order.unwrap_or(u64::MAX));

        for ancestor_id in exec_list {
            if self.modules[&ancestor_id].status == ModuleStatus::EvaluationError
                || self.modules[&ancestor_id].status == ModuleStatus::Evaluated
            {
                continue;
            }
            match self.execute_module_body(ancestor_id) {
                Ok(true) => {
                    self.async_module_execution_fulfilled(ancestor_id);
                }
                Ok(false) => {
                    // Ancestor itself hit a top-level `await`.
                }
                Err(err) => {
                    self.async_module_execution_rejected(ancestor_id, err);
                }
            }
        }
    }

    fn gather_available_ancestors(&mut self, module_id: ModuleId, exec_list: &mut Vec<ModuleId>) {
        let parents = self.modules[&module_id].async_parent_modules.clone();
        for parent_id in parents {
            if exec_list.contains(&parent_id) {
                continue;
            }
            let parent_status = self.modules[&parent_id].status;
            if parent_status == ModuleStatus::EvaluationError
                || parent_status == ModuleStatus::Evaluated
            {
                continue;
            }
            let remaining = {
                let p = match self.modules.get_mut(&parent_id) {
                    Some(p) => p,
                    None => continue,
                };
                p.pending_async_dependencies = p.pending_async_dependencies.saturating_sub(1);
                p.pending_async_dependencies
            };
            if remaining == 0 {
                exec_list.push(parent_id);
            }
        }
    }

    fn async_module_execution_rejected(&mut self, module_id: ModuleId, error: ModuleError) {
        if self.modules[&module_id].status == ModuleStatus::EvaluationError {
            return;
        }
        let parents = {
            let m = match self.modules.get_mut(&module_id) {
                Some(m) => m,
                None => return,
            };
            m.async_evaluation = false;
            m.status = ModuleStatus::EvaluationError;
            m.evaluation_error = Some(error.clone());
            m.async_parent_modules.clone()
        };
        for parent_id in parents {
            self.async_module_execution_rejected(parent_id, error.clone());
        }
    }

    fn build_eval_result(
        &self,
        root_module: ModuleId,
        completion: EvalCompletion,
    ) -> ModuleEvalResult {
        let evaluated_modules = self
            .modules
            .values()
            .filter(|m| m.status == ModuleStatus::Evaluated)
            .map(|m| m.id)
            .collect();
        ModuleEvalResult {
            root_module,
            completion,
            sccs: self.last_sccs.clone(),
            execution_trace: self.execution_trace.clone(),
            evaluated_modules,
        }
    }
}
