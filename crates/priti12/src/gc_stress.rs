#![forbid(unsafe_code)]
//! Generational GC Analysis, Heap Fragmentation Census, Adaptive Pause-Budget
//! Controller, and Incremental Tri-Color GC Stress Verification for `priti12`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.
//! Does NOT add any fields to [`crate::heap::Object`] (preserves `size_guard::object_stays_small`).
//!
//! ## Architecture
//! 1. **Generational Nursery, Card Table & Remembered Set (`WriteBarrierAnalyzer`)**:
//!    - Side-table generational metadata (`Nursery` / `Survivor` / `Old`) indexed by `ObjRef`.
//!    - Coarse-grained `CardTable` (configurable shift, default 64 objects per card) and exact
//!      `RememberedSet` for old-to-young cross-generational pointer tracking.
//!    - Missed-barrier auditor (`verify_against_heap`) and strong tri-color invariant verifier
//!      (`audit_tri_color_invariant`).
//! 2. **Heap Fragmentation & Live-Object Census (`HeapCensus`)**:
//!    - Per-`ObjectKind` live object counts and estimated byte footprints.
//!    - Arena density, free-list contiguous run & external fragmentation metrics, hidden-class
//!      (`Shape`) distribution, and Tarjan SCC reference-cycle detector (`CycleReport`).
//! 3. **Adaptive Incremental Pause-Budget Controller (`GcBudgetController`)**:
//!    - EWMA throughput estimator that dynamically tunes mark/sweep slice budgets to hold
//!      incremental pauses within a target frame budget (e.g., 2 ms target / 4 ms hard cap).
//!    - `PauseHistogram` with logarithmic microsecond buckets and exact P50/P90/P95/P99/Max stats.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::Instant;

use crate::gc::{Color, GcPhase, IncrementalGc};
use crate::heap::{CtxRef, DICT_SHAPE, Heap, IterState, ObjRef, Object, ObjectKind, PromiseHelperKind, Slot};
use crate::value::Val;

// ============================================================================
// PART 1: GENERATIONAL NURSERY, CARD TABLE & WRITE-BARRIER ANALYZER
// ============================================================================

/// Generational space classification stored in a side table (zero bloat on `Object`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Generation {
    /// Newly allocated object (age 0).
    Nursery,
    /// Survived at least one minor collection, below tenuring threshold.
    Survivor,
    /// Tenured long-lived object; outbound pointers to young objects are tracked via card table.
    Old,
}

/// Configuration for generational nursery tracking and card-table granularity.
#[derive(Clone, Copy, Debug)]
pub struct NurseryConfig {
    /// Soft cap on nursery objects before recommending a minor collection.
    pub max_nursery_objects: usize,
    /// Number of minor GC cycles an object must survive before tenuring to `Old`.
    pub tenuring_threshold: u8,
    /// Log2 objects per card in [`CardTable`] (default `6` => 64 objects/card).
    pub card_shift: u32,
    /// Target survivor ratio (0.0..=1.0) above which tenuring threshold tightens.
    pub target_survival_ratio: f64,
}

impl Default for NurseryConfig {
    fn default() -> Self {
        Self {
            max_nursery_objects: 4_096,
            tenuring_threshold: 3,
            card_shift: 6,
            target_survival_ratio: 0.25,
        }
    }
}

/// State of one card in the generational [`CardTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CardState {
    Clean = 0,
    Dirty = 1,
    Scanning = 2,
}

/// Coarse-grained card table partitioning `heap.objects` into fixed-size power-of-two stripes.
#[derive(Clone, Debug)]
pub struct CardTable {
    card_shift: u32,
    cards: Vec<CardState>,
    dirty_count: usize,
    total_marks: u64,
}

impl CardTable {
    pub fn new(card_shift: u32, initial_objects: usize) -> Self {
        let shift = card_shift.clamp(2, 12);
        let num_cards = Self::cards_needed(initial_objects, shift);
        Self {
            card_shift: shift,
            cards: vec![CardState::Clean; num_cards],
            dirty_count: 0,
            total_marks: 0,
        }
    }

    #[inline]
    const fn cards_needed(obj_count: usize, shift: u32) -> usize {
        if obj_count == 0 {
            0
        } else {
            ((obj_count - 1) >> shift) + 1
        }
    }

    #[inline]
    pub const fn card_size(&self) -> usize {
        1usize << self.card_shift
    }

    #[inline]
    pub const fn card_of(&self, obj: ObjRef) -> usize {
        (obj.0 as usize) >> self.card_shift
    }

    pub fn ensure_capacity(&mut self, obj_count: usize) {
        let needed = Self::cards_needed(obj_count, self.card_shift);
        if needed > self.cards.len() {
            self.cards.resize(needed, CardState::Clean);
        }
    }

    /// Marks the card containing `parent` as `Dirty` (idempotent).
    #[inline]
    pub fn mark_dirty(&mut self, parent: ObjRef) {
        let idx = self.card_of(parent);
        if idx >= self.cards.len() {
            self.cards.resize(idx + 1, CardState::Clean);
        }
        if self.cards[idx] != CardState::Dirty {
            self.cards[idx] = CardState::Dirty;
            self.dirty_count += 1;
        }
        self.total_marks += 1;
    }

    #[inline]
    pub fn is_dirty(&self, parent: ObjRef) -> bool {
        let idx = self.card_of(parent);
        self.cards.get(idx).copied() == Some(CardState::Dirty)
    }

    pub fn clear_card(&mut self, card_idx: usize) {
        if let Some(slot) = self.cards.get_mut(card_idx)
            && *slot == CardState::Dirty
        {
            *slot = CardState::Clean;
            self.dirty_count = self.dirty_count.saturating_sub(1);
        }
    }

    pub fn clear_all(&mut self) {
        for c in &mut self.cards {
            *c = CardState::Clean;
        }
        self.dirty_count = 0;
    }

    pub fn dirty_cards(&self) -> Vec<usize> {
        self.cards
            .iter()
            .enumerate()
            .filter_map(|(i, &s)| if s == CardState::Dirty { Some(i) } else { None })
            .collect()
    }

    pub fn objects_in_card(&self, card_idx: usize, total_objs: usize) -> Range<usize> {
        let start = card_idx << self.card_shift;
        let end = (start + self.card_size()).min(total_objs);
        start.min(total_objs)..end
    }

    pub fn card_count(&self) -> usize {
        self.cards.len()
    }

    pub fn dirty_count(&self) -> usize {
        self.dirty_count
    }

    pub fn total_marks(&self) -> u64 {
        self.total_marks
    }

    pub fn dirty_ratio(&self) -> f64 {
        if self.cards.is_empty() {
            0.0
        } else {
            self.dirty_count as f64 / self.cards.len() as f64
        }
    }
}

/// Exact remembered set storing cross-generational `Old -> Young` references.
#[derive(Clone, Debug, Default)]
pub struct RememberedSet {
    /// Map from `Old` parent to the set of `Young` children it has referenced.
    entries: HashMap<ObjRef, Vec<ObjRef>>,
    total_insertions: u64,
}

impl RememberedSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an `Old -> Young` edge, deduplicating within the parent's slot list.
    pub fn insert(&mut self, old_parent: ObjRef, young_child: ObjRef) {
        let list = self.entries.entry(old_parent).or_default();
        if !list.contains(&young_child) {
            list.push(young_child);
            self.total_insertions += 1;
        }
    }

    pub fn contains_edge(&self, old_parent: ObjRef, young_child: ObjRef) -> bool {
        self.entries
            .get(&old_parent)
            .is_some_and(|list| list.contains(&young_child))
    }

    pub fn parent_count(&self) -> usize {
        self.entries.len()
    }

    pub fn edge_count(&self) -> usize {
        self.entries.values().map(|v| v.len()).sum()
    }

    pub fn total_insertions(&self) -> u64 {
        self.total_insertions
    }

    /// Collects all young objects referenced by any old object in the remembered set.
    pub fn young_roots(&self) -> Vec<ObjRef> {
        let mut out = Vec::with_capacity(self.edge_count());
        let mut seen = HashSet::new();
        for children in self.entries.values() {
            for &c in children {
                if seen.insert(c) {
                    out.push(c);
                }
            }
        }
        out
    }

    /// Removes entries where the parent is dead/non-Old or the child has been promoted to Old or freed.
    pub fn prune(&mut self, heap: &Heap, generations: &[Generation]) {
        self.entries.retain(|&parent, children| {
            let p_idx = parent.0 as usize;
            let p_old = heap.is_live(parent)
                && generations.get(p_idx).copied() == Some(Generation::Old);
            if !p_old {
                return false;
            }
            children.retain(|&child| {
                let c_idx = child.0 as usize;
                heap.is_live(child)
                    && matches!(
                        generations.get(c_idx).copied(),
                        Some(Generation::Nursery | Generation::Survivor)
                    )
            });
            !children.is_empty()
        });
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Telemetry counters for the generational + tri-color write-barrier analyzer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteBarrierStats {
    pub total_writes_observed: u64,
    pub old_to_young_hits: u64,
    pub same_or_young_skips: u64,
    pub tricolor_black_to_white_hits: u64,
    pub minor_cycles_run: u64,
    pub total_promoted_to_old: u64,
    pub total_nursery_reclaimed: u64,
    /// Tenuring age distribution: `age_histogram[age]` counts survivors at each age `0..16`.
    pub age_histogram: [u64; 16],
}

/// Summary returned by [`WriteBarrierAnalyzer::run_minor_promotion_pass`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MinorGcReport {
    pub nursery_scanned: usize,
    pub survivors: usize,
    pub promoted_to_old: usize,
    pub dead_young_detected: usize,
    pub survival_ratio: f64,
    pub dirty_cards_scanned: usize,
    pub remset_edges_after: usize,
    pub elapsed_us: u64,
}

/// Generational nursery, card-table, remembered-set, and tri-color write-barrier analyzer.
#[derive(Clone, Debug)]
pub struct WriteBarrierAnalyzer {
    pub config: NurseryConfig,
    pub generations: Vec<Generation>,
    pub ages: Vec<u8>,
    pub card_table: CardTable,
    pub remset: RememberedSet,
    pub stats: WriteBarrierStats,
}

impl WriteBarrierAnalyzer {
    pub fn new(config: NurseryConfig) -> Self {
        Self {
            card_table: CardTable::new(config.card_shift, 0),
            config,
            generations: Vec::new(),
            ages: Vec::new(),
            remset: RememberedSet::new(),
            stats: WriteBarrierStats::default(),
        }
    }

    /// Synchronizes generational tables with the current `heap.objects.len()`.
    pub fn sync_with_heap(&mut self, heap: &Heap) {
        let n = heap.objects.len();
        if self.generations.len() < n {
            self.generations.resize(n, Generation::Nursery);
            self.ages.resize(n, 0);
        }
        self.card_table.ensure_capacity(n);
    }

    /// Registers a freshly allocated object in `Nursery` with age 0.
    pub fn on_alloc(&mut self, o: ObjRef) {
        let idx = o.0 as usize;
        if idx >= self.generations.len() {
            self.generations.resize(idx + 1, Generation::Nursery);
            self.ages.resize(idx + 1, 0);
        }
        self.generations[idx] = Generation::Nursery;
        self.ages[idx] = 0;
        self.card_table.ensure_capacity(idx + 1);
    }

    /// Directly sets an object's generation (useful for pre-tenured realm/builtin roots).
    pub fn set_generation(&mut self, o: ObjRef, generation: Generation) {
        let idx = o.0 as usize;
        if idx >= self.generations.len() {
            self.generations.resize(idx + 1, Generation::Nursery);
            self.ages.resize(idx + 1, 0);
        }
        self.generations[idx] = generation;
        if generation == Generation::Old {
            self.ages[idx] = self.config.tenuring_threshold;
        }
        self.card_table.ensure_capacity(idx + 1);
    }

    #[inline]
    pub fn generation_of(&self, o: ObjRef) -> Generation {
        self.generations.get(o.0 as usize).copied().unwrap_or(Generation::Nursery)
    }

    #[inline]
    pub fn age_of(&self, o: ObjRef) -> u8 {
        self.ages.get(o.0 as usize).copied().unwrap_or(0)
    }

    /// Observes a pointer store `parent.slot = child`:
    /// - Updates `CardTable` and `RememberedSet` whenever `Old -> Young`.
    /// - Optionally forwards to [`IncrementalGc::write_barrier_obj`] when marking is active.
    pub fn on_write(
        &mut self,
        parent: ObjRef,
        child: ObjRef,
        gc: Option<&mut IncrementalGc>,
    ) {
        self.stats.total_writes_observed += 1;
        let p_gen = self.generation_of(parent);
        let c_gen = self.generation_of(child);

        if p_gen == Generation::Old && c_gen != Generation::Old {
            self.card_table.mark_dirty(parent);
            self.remset.insert(parent, child);
            self.stats.old_to_young_hits += 1;
        } else {
            self.stats.same_or_young_skips += 1;
        }

        if let Some(inc_gc) = gc {
            let before = inc_gc.stats.write_barrier_hits;
            inc_gc.write_barrier_obj(parent, child);
            if inc_gc.stats.write_barrier_hits > before {
                self.stats.tricolor_black_to_white_hits += 1;
            }
        }
    }

    /// Counts live objects currently in `Nursery` or `Survivor`.
    pub fn young_live_count(&self, heap: &Heap) -> usize {
        let limit = self.generations.len().min(heap.objects.len());
        let mut count = 0usize;
        for i in 0..limit {
            if !matches!(heap.objects[i].kind, ObjectKind::Free)
                && self.generations[i] != Generation::Old
            {
                count += 1;
            }
        }
        count
    }

    /// Returns `true` if nursery occupancy has reached `config.max_nursery_objects`.
    pub fn should_minor_gc(&self, heap: &Heap) -> bool {
        self.young_live_count(heap) >= self.config.max_nursery_objects
    }

    /// Executes a generational minor-GC simulation/promotion pass:
    /// traces young objects reachable from `roots` + dirty cards + remembered set,
    /// increments survivor ages, promotes tenured objects to `Old`, and clears cards.
    pub fn run_minor_promotion_pass(&mut self, heap: &Heap, roots: &[ObjRef]) -> MinorGcReport {
        let t0 = Instant::now();
        self.sync_with_heap(heap);

        let total_objs = heap.objects.len();
        let mut young_live_before = 0usize;
        for i in 0..total_objs {
            if !matches!(heap.objects[i].kind, ObjectKind::Free)
                && self.generations[i] != Generation::Old
            {
                young_live_before += 1;
            }
        }

        // Gather young roots from stack roots, remembered set, and dirty cards.
        let mut worklist: Vec<ObjRef> = Vec::new();
        let mut visited_young: HashSet<ObjRef> = HashSet::new();

        for &r in roots {
            if heap.is_live(r) && self.generation_of(r) != Generation::Old && visited_young.insert(r)
            {
                worklist.push(r);
            }
        }
        for yr in self.remset.young_roots() {
            if heap.is_live(yr)
                && self.generation_of(yr) != Generation::Old
                && visited_young.insert(yr)
            {
                worklist.push(yr);
            }
        }

        let dirty_cards = self.card_table.dirty_cards();
        let dirty_cards_scanned = dirty_cards.len();
        for card_idx in dirty_cards {
            for obj_idx in self.card_table.objects_in_card(card_idx, total_objs) {
                let parent = ObjRef(obj_idx as u32);
                if heap.is_live(parent) && self.generations[obj_idx] == Generation::Old {
                    for child in outgoing_obj_refs(&heap.objects[obj_idx]) {
                        if heap.is_live(child)
                            && self.generation_of(child) != Generation::Old
                            && visited_young.insert(child)
                        {
                            worklist.push(child);
                        }
                    }
                }
            }
        }

        // BFS/DFS through young-generation subgraph.
        while let Some(o) = worklist.pop() {
            if let Some(obj) = heap.objects.get(o.0 as usize) {
                for child in outgoing_obj_refs(obj) {
                    if heap.is_live(child)
                        && self.generation_of(child) != Generation::Old
                        && visited_young.insert(child)
                    {
                        worklist.push(child);
                    }
                }
            }
        }

        // Age survivors and promote those reaching `tenuring_threshold`.
        let mut promoted = 0usize;
        let mut survivors = 0usize;
        for &o in &visited_young {
            let idx = o.0 as usize;
            let new_age = self.ages[idx].saturating_add(1);
            self.ages[idx] = new_age;
            let hist_bucket = (new_age as usize).min(15);
            self.stats.age_histogram[hist_bucket] += 1;
            if new_age >= self.config.tenuring_threshold {
                self.generations[idx] = Generation::Old;
                promoted += 1;
            } else {
                self.generations[idx] = Generation::Survivor;
                survivors += 1;
            }
        }

        let dead_young = young_live_before.saturating_sub(visited_young.len());
        self.card_table.clear_all();
        self.remset.prune(heap, &self.generations);

        // Rebuild dirty cards for any remaining old->young edges in remset.
        for (&parent, _) in &self.remset.entries {
            self.card_table.mark_dirty(parent);
        }

        self.stats.minor_cycles_run += 1;
        self.stats.total_promoted_to_old += promoted as u64;
        self.stats.total_nursery_reclaimed += dead_young as u64;

        let survival_ratio = if young_live_before == 0 {
            0.0
        } else {
            visited_young.len() as f64 / young_live_before as f64
        };

        MinorGcReport {
            nursery_scanned: young_live_before,
            survivors,
            promoted_to_old: promoted,
            dead_young_detected: dead_young,
            survival_ratio,
            dirty_cards_scanned,
            remset_edges_after: self.remset.edge_count(),
            elapsed_us: t0.elapsed().as_micros() as u64,
        }
    }

    /// Audits the entire heap for any `Old -> Young` pointer NOT recorded in `remset`
    /// or `card_table`. Returns a list of `(old_parent, young_child)` missed barriers.
    pub fn verify_remembered_set(&self, heap: &Heap) -> Vec<(ObjRef, ObjRef)> {
        let mut missed = Vec::new();
        let limit = self.generations.len().min(heap.objects.len());
        for i in 0..limit {
            if matches!(heap.objects[i].kind, ObjectKind::Free) {
                continue;
            }
            if self.generations[i] != Generation::Old {
                continue;
            }
            let parent = ObjRef(i as u32);
            for child in outgoing_obj_refs(&heap.objects[i]) {
                if heap.is_live(child) && self.generation_of(child) != Generation::Old {
                    let tracked = self.remset.contains_edge(parent, child)
                        && self.card_table.is_dirty(parent);
                    if !tracked {
                        missed.push((parent, child));
                    }
                }
            }
        }
        missed
    }
}

/// Audits the strong tri-color invariant: during `GcPhase::Marking` or `GcPhase::Remark`,
/// no `Black` object may directly hold a strong pointer to a `White` object.
/// Returns all violating `(black_parent, white_child)` pairs (empty == invariant holds!).
pub fn audit_tri_color_invariant(heap: &Heap, gc: &IncrementalGc) -> Vec<(ObjRef, ObjRef)> {
    let mut violations = Vec::new();
    if !matches!(gc.phase, GcPhase::Marking | GcPhase::Remark) {
        return violations;
    }
    let limit = gc.obj_colors.len().min(heap.objects.len());
    for i in 0..limit {
        if matches!(heap.objects[i].kind, ObjectKind::Free) {
            continue;
        }
        if gc.obj_colors[i] != Color::Black {
            continue;
        }
        let parent = ObjRef(i as u32);
        for child in outgoing_obj_refs(&heap.objects[i]) {
            let cidx = child.0 as usize;
            if cidx < limit
                && !matches!(heap.objects[cidx].kind, ObjectKind::Free)
                && gc.obj_colors[cidx] == Color::White
            {
                violations.push((parent, child));
            }
        }
    }
    violations
}

/// Extracts all strong outgoing [`ObjRef`] edges from one [`Object`].
/// Weak containers (`WeakMap`, `WeakSet`, `WeakRef`, `FinalizationRegistry`) do not strongly
/// retain their weak keys/targets.
pub(crate) fn outgoing_obj_refs(obj: &Object) -> Vec<ObjRef> {
    let mut refs = Vec::new();
    if let Some(p) = obj.proto {
        refs.push(p);
    }
    for slot in &obj.slots {
        push_slot_refs(slot, &mut refs);
    }
    if let Some(dict) = &obj.dict {
        for (_, prop) in dict.iter() {
            push_slot_refs(&prop.slot, &mut refs);
        }
    }
    if let Some(syms) = &obj.symbols {
        for (_, prop) in syms.iter() {
            push_slot_refs(&prop.slot, &mut refs);
        }
    }
    if let Some(priv_map) = &obj.private {
        for slot in priv_map.values() {
            push_slot_refs(slot, &mut refs);
        }
    }
    match &obj.kind {
        ObjectKind::Array(elems) => {
            for v in elems {
                if let Val::Object(o) = v {
                    refs.push(*o);
                }
            }
        }
        ObjectKind::Closure { this, home, field_init, arrow_env, .. } => {
            if let Some(Val::Object(o)) = this {
                refs.push(*o);
            }
            refs.extend(arrow_env.iter().copied());
            if let Some(h) = home {
                refs.push(*h);
            }
            if let Some(fi) = field_init {
                refs.push(*fi);
            }
        }
        ObjectKind::Bound { target, this, args } => {
            refs.push(*target);
            if let Val::Object(o) = this {
                refs.push(*o);
            }
            for a in args {
                if let Val::Object(o) = a {
                    refs.push(*o);
                }
            }
        }
        ObjectKind::Map(m) => {
            for (k, v) in m.iter() {
                if let Val::Object(o) = k {
                    refs.push(*o);
                }
                if let Val::Object(o) = v {
                    refs.push(*o);
                }
            }
        }
        ObjectKind::Set(s) => {
            for v in s.iter() {
                if let Val::Object(o) = v {
                    refs.push(*o);
                }
            }
        }
        ObjectKind::Proxy(pd) => {
            refs.push(pd.target);
            refs.push(pd.handler);
        }
        ObjectKind::DataView { buffer, .. } | ObjectKind::TypedArray { buffer, .. } => {
            refs.push(*buffer);
        }
        ObjectKind::PromiseResolver { promise, .. } => {
            refs.push(*promise);
        }
        ObjectKind::PromiseHelper(h) => match h {
            PromiseHelperKind::Finally { on_finally, ctor, .. } => {
                if let Val::Object(o) = on_finally {
                    refs.push(*o);
                }
                if let Val::Object(o) = ctor {
                    refs.push(*o);
                }
            }
            PromiseHelperKind::ReturnValue(v) | PromiseHelperKind::ThrowValue(v) => {
                if let Val::Object(o) = v {
                    refs.push(*o);
                }
            }
            PromiseHelperKind::AllElement { values, keys, .. }
            | PromiseHelperKind::AllSettledElement { values, keys, .. } => {
                refs.push(*values);
                if let Some(k) = keys {
                    refs.push(*k);
                }
            }
            PromiseHelperKind::AnyReject { errors, .. } => {
                refs.push(*errors);
            }
            PromiseHelperKind::AsyncDisposeStep { cap, .. } => refs.push(*cap),
            PromiseHelperKind::CloseSyncIterator(Val::Object(o)) => refs.push(*o),
            PromiseHelperKind::AsyncGenReturn { generator, .. } => refs.push(*generator),
            _ => {}
        },
        ObjectKind::Iterator(it) => match it {
            IterState::Array { target, .. }
            | IterState::Indexed { target, .. }
            | IterState::Collection { target, .. }
            | IterState::AsyncFromSync(target) => refs.push(*target),
            IterState::Keys { obj: Some(t), .. } => refs.push(*t),
            IterState::Script { iterator, next } => {
                if let Val::Object(o) = iterator {
                    refs.push(*o);
                }
                if let Val::Object(o) = next {
                    refs.push(*o);
                }
            }
            IterState::RegExpString { matcher: Val::Object(o), .. } => refs.push(*o),
            _ => {}
        },
        // Weak containers intentionally excluded from strong edges:
        ObjectKind::WeakMap(_)
        | ObjectKind::WeakSet(_)
        | ObjectKind::WeakRef(_)
        | ObjectKind::FinalizationRegistry(_) => {}
        _ => {}
    }
    refs
}

fn push_slot_refs(slot: &Slot, out: &mut Vec<ObjRef>) {
    match slot {
        Slot::Data(Val::Object(o)) => out.push(*o),
        Slot::Accessor { get, set } => {
            if let Some(g) = get {
                out.push(*g);
            }
            if let Some(s) = set {
                out.push(*s);
            }
        }
        _ => {}
    }
}

// ============================================================================
// PART 2: HEAP FRAGMENTATION & LIVE-OBJECT CENSUS (`HeapCensus`)
// ============================================================================

/// Categorized object-kind bucket for [`HeapCensus`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectKindBucket {
    Ordinary = 0,
    Array = 1,
    Closure = 2,
    NativeOrHost = 3,
    MapOrSet = 4,
    WeakContainer = 5,
    TypedArrayOrBuffer = 6,
    PromiseOrGenerator = 7,
    RegExpOrDate = 8,
    BoxedPrimitive = 9,
    ProxyOrError = 10,
    Other = 11,
    Free = 12,
}

impl ObjectKindBucket {
    pub const COUNT: usize = 13;

    pub const fn name(self) -> &'static str {
        match self {
            Self::Ordinary => "Ordinary",
            Self::Array => "Array",
            Self::Closure => "Closure",
            Self::NativeOrHost => "NativeOrHost",
            Self::MapOrSet => "MapOrSet",
            Self::WeakContainer => "WeakContainer",
            Self::TypedArrayOrBuffer => "TypedArrayOrBuffer",
            Self::PromiseOrGenerator => "PromiseOrGenerator",
            Self::RegExpOrDate => "RegExpOrDate",
            Self::BoxedPrimitive => "BoxedPrimitive",
            Self::ProxyOrError => "ProxyOrError",
            Self::Other => "Other",
            Self::Free => "Free",
        }
    }

    pub(crate) fn classify(kind: &ObjectKind) -> Self {
        match kind {
            ObjectKind::Ordinary => Self::Ordinary,
            ObjectKind::Array(_) => Self::Array,
            ObjectKind::Closure { .. } | ObjectKind::Bound { .. } => Self::Closure,
            ObjectKind::Native { .. } | ObjectKind::HostFn { .. } => Self::NativeOrHost,
            ObjectKind::Map(_) | ObjectKind::Set(_) => Self::MapOrSet,
            ObjectKind::WeakMap(_)
            | ObjectKind::WeakSet(_)
            | ObjectKind::WeakRef(_)
            | ObjectKind::FinalizationRegistry(_) => Self::WeakContainer,
            ObjectKind::ArrayBuffer { .. }
            | ObjectKind::DataView { .. }
            | ObjectKind::TypedArray { .. } => Self::TypedArrayOrBuffer,
            ObjectKind::Promise(_)
            | ObjectKind::PromiseResolver { .. }
            | ObjectKind::PromiseHelper(_)
            | ObjectKind::Generator(_) => Self::PromiseOrGenerator,
            ObjectKind::RegExp(_) | ObjectKind::Date(_) => Self::RegExpOrDate,
            ObjectKind::BooleanBox(_)
            | ObjectKind::NumberBox(_)
            | ObjectKind::BigIntBox(_)
            | ObjectKind::StringBox(_)
            | ObjectKind::SymbolBox(_) => Self::BoxedPrimitive,
            ObjectKind::Proxy(_) | ObjectKind::ProxyRevoker(_) | ObjectKind::Error => {
                Self::ProxyOrError
            }
            ObjectKind::Free => Self::Free,
            _ => Self::Other,
        }
    }
}

/// Live object count and estimated byte footprint for one [`ObjectKindBucket`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KindStats {
    pub count: usize,
    pub estimated_bytes: usize,
}

/// Free-list fragmentation metrics across the object arena.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FreeListRunStats {
    pub total_free_slots: usize,
    pub contiguous_runs: usize,
    pub largest_free_run: usize,
    pub median_free_run: usize,
    /// `0.0` when all free slots form one contiguous block (or 0 free slots); approaches `1.0`
    /// when free slots are scattered as single-slot holes.
    pub external_fragmentation_ratio: f64,
}

/// Hidden-class (`Shape`) population statistics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShapeCensus {
    pub total_shapes: usize,
    pub dict_mode_objects: usize,
    pub fast_shape_objects: usize,
    /// Top shapes sorted descending by `(shape_id, live_object_count)`.
    pub top_shapes: Vec<(u32, usize)>,
}

/// Strongly-connected-component reference-cycle report over live heap objects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CycleReport {
    pub live_nodes_analyzed: usize,
    pub cycle_count: usize,
    pub objects_in_cycles: usize,
    pub largest_cycle_len: usize,
}

/// Complete heap snapshot for fragmentation, density, and memory diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub struct HeapCensus {
    pub total_object_slots: usize,
    pub live_objects: usize,
    pub free_objects: usize,
    pub arena_density: f64,
    pub total_context_slots: usize,
    pub live_contexts: usize,
    pub free_contexts: usize,
    pub estimated_live_bytes: usize,
    pub estimated_arena_bytes: usize,
    pub memory_overhead_ratio: f64,
    pub by_kind: [KindStats; ObjectKindBucket::COUNT],
    pub free_runs: FreeListRunStats,
    pub shapes: ShapeCensus,
}

/// Delta between two [`HeapCensus`] snapshots (`after - before`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeapCensusDiff {
    pub live_objects_delta: isize,
    pub free_objects_delta: isize,
    pub live_bytes_delta: isize,
    pub density_delta: f64,
    pub fragmentation_delta: f64,
}

impl HeapCensus {
    /// Captures a complete single-pass census of `heap`.
    pub fn capture(heap: &Heap) -> Self {
        let obj_base_size = std::mem::size_of::<Object>();
        let slot_size = std::mem::size_of::<Slot>();
        let val_size = std::mem::size_of::<Val>();

        let mut by_kind = [KindStats::default(); ObjectKindBucket::COUNT];
        let mut live_objects = 0usize;
        let mut free_objects = 0usize;
        let mut estimated_live_bytes = 0usize;
        let mut dict_mode_objects = 0usize;
        let mut fast_shape_objects = 0usize;
        let mut shape_counts: HashMap<u32, usize> = HashMap::new();

        // Contiguous free-run tracking
        let mut free_run_lengths: Vec<usize> = Vec::new();
        let mut cur_free_run = 0usize;

        for obj in &heap.objects {
            let bucket = ObjectKindBucket::classify(&obj.kind);
            if bucket == ObjectKindBucket::Free {
                free_objects += 1;
                cur_free_run += 1;
                by_kind[bucket as usize].count += 1;
                by_kind[bucket as usize].estimated_bytes += obj_base_size;
                continue;
            }
            if cur_free_run > 0 {
                free_run_lengths.push(cur_free_run);
                cur_free_run = 0;
            }
            live_objects += 1;
            if obj.shape == DICT_SHAPE {
                dict_mode_objects += 1;
            } else {
                fast_shape_objects += 1;
                *shape_counts.entry(obj.shape.0).or_insert(0) += 1;
            }

            let mut est = obj_base_size + obj.slots.capacity() * slot_size;
            if let Some(d) = &obj.dict {
                est += d.iter().count() * (std::mem::size_of::<String>() + slot_size + 16);
            }
            if let Some(s) = &obj.symbols {
                est += s.capacity() * (8 + slot_size);
            }
            est += match &obj.kind {
                ObjectKind::Array(v) => v.capacity() * val_size,
                ObjectKind::ArrayBuffer { data, .. } => data.capacity(),
                ObjectKind::Map(m) => m.len() * (val_size * 2 + 16),
                ObjectKind::Set(s) => s.len() * (val_size + 16),
                ObjectKind::WeakMap(m) => m.capacity() * (val_size + 16),
                ObjectKind::WeakSet(s) => s.capacity() * 16,
                ObjectKind::StringBox(s) => s.len(),
                _ => 0,
            };

            by_kind[bucket as usize].count += 1;
            by_kind[bucket as usize].estimated_bytes += est;
            estimated_live_bytes += est;
        }
        if cur_free_run > 0 {
            free_run_lengths.push(cur_free_run);
        }

        let free_runs = if free_run_lengths.is_empty() {
            FreeListRunStats::default()
        } else {
            free_run_lengths.sort_unstable();
            let largest = *free_run_lengths.last().unwrap_or(&0);
            let median = free_run_lengths[free_run_lengths.len() / 2];
            let frag = if free_objects == 0 {
                0.0
            } else {
                1.0 - (largest as f64 / free_objects as f64)
            };
            FreeListRunStats {
                total_free_slots: free_objects,
                contiguous_runs: free_run_lengths.len(),
                largest_free_run: largest,
                median_free_run: median,
                external_fragmentation_ratio: frag,
            }
        };

        let mut top_shapes: Vec<(u32, usize)> = shape_counts.into_iter().collect();
        top_shapes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top_shapes.truncate(8);

        let total_object_slots = heap.objects.len();
        let arena_density = if total_object_slots == 0 {
            1.0
        } else {
            live_objects as f64 / total_object_slots as f64
        };

        let total_context_slots = heap.contexts.len();
        let live_contexts = heap.contexts.iter().filter(|c| !c.free).count();
        let free_contexts = total_context_slots.saturating_sub(live_contexts);

        let estimated_arena_bytes = heap.objects.capacity() * obj_base_size
            + estimated_live_bytes.saturating_sub(live_objects * obj_base_size);
        let memory_overhead_ratio = if estimated_live_bytes == 0 {
            1.0
        } else {
            estimated_arena_bytes as f64 / estimated_live_bytes as f64
        };

        Self {
            total_object_slots,
            live_objects,
            free_objects,
            arena_density,
            total_context_slots,
            live_contexts,
            free_contexts,
            estimated_live_bytes,
            estimated_arena_bytes,
            memory_overhead_ratio,
            by_kind,
            free_runs,
            shapes: ShapeCensus {
                total_shapes: heap.shapes.len(),
                dict_mode_objects,
                fast_shape_objects,
                top_shapes,
            },
        }
    }

    /// Computes `after - self` deltas.
    pub fn diff(&self, after: &HeapCensus) -> HeapCensusDiff {
        HeapCensusDiff {
            live_objects_delta: after.live_objects as isize - self.live_objects as isize,
            free_objects_delta: after.free_objects as isize - self.free_objects as isize,
            live_bytes_delta: after.estimated_live_bytes as isize
                - self.estimated_live_bytes as isize,
            density_delta: after.arena_density - self.arena_density,
            fragmentation_delta: after.free_runs.external_fragmentation_ratio
                - self.free_runs.external_fragmentation_ratio,
        }
    }

    /// Formats a compact human-readable diagnostic report.
    pub fn format_report(&self) -> String {
        let mut s = format!(
            "HeapCensus: live={}/{} ({:.1}% density), free={} (runs={}, frag={:.2}), bytes={} (~{:.2}x arena)\n",
            self.live_objects,
            self.total_object_slots,
            self.arena_density * 100.0,
            self.free_objects,
            self.free_runs.contiguous_runs,
            self.free_runs.external_fragmentation_ratio,
            self.estimated_live_bytes,
            self.memory_overhead_ratio
        );
        for (i, st) in self.by_kind.iter().enumerate() {
            if st.count > 0 {
                let name = match i {
                    0 => "Ordinary",
                    1 => "Array",
                    2 => "Closure",
                    3 => "NativeOrHost",
                    4 => "MapOrSet",
                    5 => "WeakContainer",
                    6 => "TypedArrayOrBuffer",
                    7 => "PromiseOrGenerator",
                    8 => "RegExpOrDate",
                    9 => "BoxedPrimitive",
                    10 => "ProxyOrError",
                    11 => "Other",
                    _ => "Free",
                };
                s.push_str(&format!("  {name:<20} {:>7} objs  {:>10} B\n", st.count, st.estimated_bytes));
            }
        }
        s
    }
}

/// Runs iterative Tarjan strongly-connected-component analysis over live heap objects
/// to count reference cycles (including self-loops).
pub fn detect_reference_cycles(heap: &Heap) -> CycleReport {
    let n = heap.objects.len();
    let mut index_counter: u32 = 1;
    let mut indices = vec![0u32; n];
    let mut lowlink = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut adj_cache: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut live_nodes = 0usize;

    for i in 0..n {
        if matches!(heap.objects[i].kind, ObjectKind::Free) {
            continue;
        }
        live_nodes += 1;
        let mut edges: Vec<usize> = outgoing_obj_refs(&heap.objects[i])
            .into_iter()
            .map(|r| r.0 as usize)
            .filter(|&c| c < n && !matches!(heap.objects[c].kind, ObjectKind::Free))
            .collect();
        edges.sort_unstable();
        edges.dedup();
        adj_cache[i] = edges;
    }

    let mut cycle_count = 0usize;
    let mut objects_in_cycles = 0usize;
    let mut largest_cycle_len = 0usize;

    // Iterative Tarjan DFS stack: `(node, next_edge_idx)`
    let mut call_stack: Vec<(usize, usize)> = Vec::new();

    for start in 0..n {
        if matches!(heap.objects[start].kind, ObjectKind::Free) || indices[start] != 0 {
            continue;
        }
        indices[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((v, ei)) = call_stack.last_mut() {
            let v_node = *v;
            if *ei < adj_cache[v_node].len() {
                let w = adj_cache[v_node][*ei];
                *ei += 1;
                if indices[w] == 0 {
                    indices[w] = index_counter;
                    lowlink[w] = index_counter;
                    index_counter += 1;
                    tarjan_stack.push(w);
                    on_stack[w] = true;
                    call_stack.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v_node] = lowlink[v_node].min(indices[w]);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v_node]);
                }
                if lowlink[v_node] == indices[v_node] {
                    let mut scc = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        scc.push(w);
                        if w == v_node {
                            break;
                        }
                    }
                    let is_cycle = scc.len() > 1
                        || (scc.len() == 1 && adj_cache[scc[0]].contains(&scc[0]));
                    if is_cycle {
                        cycle_count += 1;
                        objects_in_cycles += scc.len();
                        largest_cycle_len = largest_cycle_len.max(scc.len());
                    }
                }
            }
        }
    }

    CycleReport {
        live_nodes_analyzed: live_nodes,
        cycle_count,
        objects_in_cycles,
        largest_cycle_len,
    }
}

// ============================================================================
// PART 3: PAUSE-TIME HISTOGRAM & ADAPTIVE INCREMENTAL GC BUDGET CONTROLLER
// ============================================================================

/// Logarithmic upper-bound bucket thresholds in microseconds (`10 us` .. `64 ms`).
pub const PAUSE_BUCKET_BOUNDS_US: [u64; 16] = [
    10,
    25,
    50,
    100,
    250,
    500,
    1_000,
    2_000,
    4_000,
    8_000,
    16_000,
    32_000,
    64_000,
    128_000,
    256_000,
    u64::MAX,
];

/// Human-readable labels corresponding to [`PAUSE_BUCKET_BOUNDS_US`].
pub const PAUSE_BUCKET_LABELS: [&str; 16] = [
    "<=10us",
    "<=25us",
    "<=50us",
    "<=100us",
    "<=250us",
    "<=500us",
    "<=1ms",
    "<=2ms",
    "<=4ms",
    "<=8ms",
    "<=16ms",
    "<=32ms",
    "<=64ms",
    "<=128ms",
    "<=256ms",
    ">256ms",
];

/// Exact + bucketed microsecond pause-time histogram for GC latency telemetry.
#[derive(Clone, Debug)]
pub struct PauseHistogram {
    buckets: [u64; 16],
    /// Exact samples retained up to `max_samples` (ring overwrite when full) for exact quantiles.
    samples: Vec<u64>,
    max_samples: usize,
    cursor: usize,
    count: u64,
    sum_us: u128,
    min_us: u64,
    max_us: u64,
}

impl Default for PauseHistogram {
    fn default() -> Self {
        Self::new(4_096)
    }
}

impl PauseHistogram {
    pub fn new(max_samples: usize) -> Self {
        let cap = max_samples.max(64);
        Self {
            buckets: [0; 16],
            samples: Vec::with_capacity(cap.min(4_096)),
            max_samples: cap,
            cursor: 0,
            count: 0,
            sum_us: 0,
            min_us: u64::MAX,
            max_us: 0,
        }
    }

    /// Records a single GC slice pause duration in microseconds.
    pub fn record_us(&mut self, duration_us: u64) {
        for (i, &bound) in PAUSE_BUCKET_BOUNDS_US.iter().enumerate() {
            if duration_us <= bound {
                self.buckets[i] += 1;
                break;
            }
        }
        if self.samples.len() < self.max_samples {
            self.samples.push(duration_us);
        } else {
            self.samples[self.cursor] = duration_us;
            self.cursor = (self.cursor + 1) % self.max_samples;
        }
        self.count += 1;
        self.sum_us += duration_us as u128;
        self.min_us = self.min_us.min(duration_us);
        self.max_us = self.max_us.max(duration_us);
    }

    pub fn count(&self) -> u64 {
        self.count
    }

    pub fn min_us(&self) -> u64 {
        if self.count == 0 { 0 } else { self.min_us }
    }

    pub fn max_us(&self) -> u64 {
        self.max_us
    }

    pub fn mean_us(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum_us as f64 / self.count as f64
        }
    }

    /// Computes the exact `p`-th percentile (`0.0 <= p <= 100.0`) over retained samples.
    pub fn percentile_us(&self, p: f64) -> u64 {
        if self.samples.is_empty() {
            return 0;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        let clamped = p.clamp(0.0, 100.0);
        let rank = ((clamped / 100.0) * (sorted.len().saturating_sub(1)) as f64).ceil() as usize;
        sorted[rank.min(sorted.len() - 1)]
    }

    pub fn p50_us(&self) -> u64 {
        self.percentile_us(50.0)
    }

    pub fn p90_us(&self) -> u64 {
        self.percentile_us(90.0)
    }

    pub fn p95_us(&self) -> u64 {
        self.percentile_us(95.0)
    }

    pub fn p99_us(&self) -> u64 {
        self.percentile_us(99.0)
    }

    /// Fraction of retained samples that stayed at or below `budget_us`.
    pub fn sla_compliance_ratio(&self, budget_us: u64) -> f64 {
        if self.samples.is_empty() {
            return 1.0;
        }
        let within = self.samples.iter().filter(|&&x| x <= budget_us).count();
        within as f64 / self.samples.len() as f64
    }

    /// Returns `(bucket_label, count)` pairs for all non-empty buckets.
    pub fn bucket_summary(&self) -> Vec<(&'static str, u64)> {
        PAUSE_BUCKET_LABELS
            .iter()
            .zip(self.buckets.iter())
            .filter_map(|(&label, &cnt)| if cnt > 0 { Some((label, cnt)) } else { None })
            .collect()
    }

    pub fn reset(&mut self) {
        self.buckets = [0; 16];
        self.samples.clear();
        self.cursor = 0;
        self.count = 0;
        self.sum_us = 0;
        self.min_us = u64::MAX;
        self.max_us = 0;
    }
}

/// Configuration for the adaptive incremental GC pause-budget controller.
#[derive(Clone, Copy, Debug)]
pub struct GcBudgetConfig {
    /// Target duration per incremental slice in microseconds (default `2_000` = 2 ms).
    pub target_slice_us: u64,
    /// Hard SLA ceiling per slice in microseconds (default `4_000` = 4 ms).
    pub hard_cap_slice_us: u64,
    pub min_mark_budget: usize,
    pub max_mark_budget: usize,
    pub initial_mark_budget: usize,
    pub min_sweep_budget: usize,
    pub max_sweep_budget: usize,
    pub initial_sweep_budget: usize,
    /// Exponentially weighted moving average smoothing factor (`0.05..=0.8`).
    pub ewma_alpha: f64,
}

impl Default for GcBudgetConfig {
    fn default() -> Self {
        Self {
            target_slice_us: 2_000,
            hard_cap_slice_us: 4_000,
            min_mark_budget: 64,
            max_mark_budget: 16_384,
            initial_mark_budget: 1_024,
            min_sweep_budget: 128,
            max_sweep_budget: 32_768,
            initial_sweep_budget: 2_048,
            ewma_alpha: 0.25,
        }
    }
}

/// Summary of one full incremental GC cycle driven by [`GcBudgetController`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CycleRunSummary {
    pub mark_slices: u64,
    pub sweep_slices: u64,
    pub remark_us: u64,
    pub total_cycle_us: u64,
    pub live_objects: usize,
    pub freed_objects: u64,
    pub cleanup_jobs: usize,
    pub tricolor_violations: usize,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_slice_us: u64,
    pub sla_compliance: f64,
}

/// Adaptive incremental GC pause-budget controller with per-phase pause histograms.
#[derive(Clone, Debug)]
pub struct GcBudgetController {
    pub config: GcBudgetConfig,
    current_mark_budget: usize,
    current_sweep_budget: usize,
    ewma_mark_objs_per_us: f64,
    ewma_sweep_slots_per_us: f64,
    pub mark_histogram: PauseHistogram,
    pub sweep_histogram: PauseHistogram,
    pub remark_histogram: PauseHistogram,
    pub all_slices_histogram: PauseHistogram,
    pub budget_overruns: u64,
    pub total_slices: u64,
    pub total_cycles_driven: u64,
}

impl Default for GcBudgetController {
    fn default() -> Self {
        Self::new(GcBudgetConfig::default())
    }
}

impl GcBudgetController {
    pub fn new(config: GcBudgetConfig) -> Self {
        Self {
            current_mark_budget: config
                .initial_mark_budget
                .clamp(config.min_mark_budget, config.max_mark_budget),
            current_sweep_budget: config
                .initial_sweep_budget
                .clamp(config.min_sweep_budget, config.max_sweep_budget),
            ewma_mark_objs_per_us: 2.0,
            ewma_sweep_slots_per_us: 8.0,
            mark_histogram: PauseHistogram::default(),
            sweep_histogram: PauseHistogram::default(),
            remark_histogram: PauseHistogram::default(),
            all_slices_histogram: PauseHistogram::default(),
            budget_overruns: 0,
            total_slices: 0,
            total_cycles_driven: 0,
            config,
        }
    }

    #[inline]
    pub fn recommended_mark_budget(&self) -> usize {
        self.current_mark_budget
    }

    #[inline]
    pub fn recommended_sweep_budget(&self) -> usize {
        self.current_sweep_budget
    }

    /// Feeds one completed mark slice observation to update throughput EWMA & adapt budget.
    pub fn observe_mark_slice(&mut self, scanned_objs: usize, elapsed_us: u64) {
        self.mark_histogram.record_us(elapsed_us);
        self.all_slices_histogram.record_us(elapsed_us);
        self.total_slices += 1;

        if elapsed_us > self.config.hard_cap_slice_us {
            self.budget_overruns += 1;
            // Aggressive multiplicative backoff on hard-cap overrun.
            let halved = (self.current_mark_budget / 2).max(self.config.min_mark_budget);
            self.current_mark_budget = halved;
        }

        if scanned_objs > 0 {
            let eff_us = elapsed_us.max(1) as f64;
            let rate = scanned_objs as f64 / eff_us;
            let a = self.config.ewma_alpha.clamp(0.05, 0.8);
            self.ewma_mark_objs_per_us = a * rate + (1.0 - a) * self.ewma_mark_objs_per_us;

            let target = (self.ewma_mark_objs_per_us * self.config.target_slice_us as f64) as usize;
            // Smooth upward ramp (at most +50% per slice) to avoid overshoot spikes.
            let max_step_up = self.current_mark_budget.saturating_add(self.current_mark_budget / 2);
            let next = target.min(max_step_up);
            self.current_mark_budget =
                next.clamp(self.config.min_mark_budget, self.config.max_mark_budget);
        }
    }

    /// Feeds one completed sweep slice observation to update throughput EWMA & adapt budget.
    pub fn observe_sweep_slice(&mut self, swept_slots: usize, elapsed_us: u64) {
        self.sweep_histogram.record_us(elapsed_us);
        self.all_slices_histogram.record_us(elapsed_us);
        self.total_slices += 1;

        if elapsed_us > self.config.hard_cap_slice_us {
            self.budget_overruns += 1;
            self.current_sweep_budget =
                (self.current_sweep_budget / 2).max(self.config.min_sweep_budget);
        }

        if swept_slots > 0 {
            let eff_us = elapsed_us.max(1) as f64;
            let rate = swept_slots as f64 / eff_us;
            let a = self.config.ewma_alpha.clamp(0.05, 0.8);
            self.ewma_sweep_slots_per_us = a * rate + (1.0 - a) * self.ewma_sweep_slots_per_us;

            let target =
                (self.ewma_sweep_slots_per_us * self.config.target_slice_us as f64) as usize;
            let max_step_up =
                self.current_sweep_budget.saturating_add(self.current_sweep_budget / 2);
            let next = target.min(max_step_up);
            self.current_sweep_budget =
                next.clamp(self.config.min_sweep_budget, self.config.max_sweep_budget);
        }
    }

    /// Feeds one atomic `Remark` phase duration.
    pub fn observe_remark(&mut self, elapsed_us: u64) {
        self.remark_histogram.record_us(elapsed_us);
        self.all_slices_histogram.record_us(elapsed_us);
        self.total_slices += 1;
        if elapsed_us > self.config.hard_cap_slice_us {
            self.budget_overruns += 1;
        }
    }

    /// Drives one full incremental tri-color GC cycle from `Idle` -> `Marking` -> `Remark` ->
    /// `Sweeping` -> `Idle`, optionally auditing the strong tri-color invariant after every
    /// mark slice when `audit_invariant` is `true`.
    pub fn drive_incremental_cycle(
        &mut self,
        gc: &mut IncrementalGc,
        heap: &mut Heap,
        roots: &[ObjRef],
        ctx_roots: &[CtxRef],
        audit_invariant: bool,
    ) -> CycleRunSummary {
        let cycle_start = Instant::now();
        let mut cycle_hist = PauseHistogram::new(2_048);
        let mut mark_slices = 0u64;
        let mut sweep_slices = 0u64;
        let mut violations = 0usize;

        gc.begin_cycle(heap);
        for &r in roots {
            gc.shade_obj(r);
        }
        for &c in ctx_roots {
            gc.shade_ctx(c);
        }

        // 1. Incremental Marking
        while gc.phase == GcPhase::Marking {
            let budget = self.recommended_mark_budget();
            let t0 = Instant::now();
            let done = gc.step_mark(heap, budget);
            let us = t0.elapsed().as_micros() as u64;
            self.observe_mark_slice(budget, us);
            cycle_hist.record_us(us);
            mark_slices += 1;
            if audit_invariant {
                violations += audit_tri_color_invariant(heap, gc).len();
            }
            if done {
                break;
            }
        }

        // 2. Atomic Remark (ephemerons + weak pruning + FinalizationRegistry)
        let rem_t0 = Instant::now();
        let cleanup_jobs = gc.finalize_remark(heap);
        let remark_us = rem_t0.elapsed().as_micros() as u64;
        self.observe_remark(remark_us);
        cycle_hist.record_us(remark_us);

        // 3. Incremental Sweeping
        while gc.phase == GcPhase::Sweeping {
            let budget = self.recommended_sweep_budget();
            let t0 = Instant::now();
            let done = gc.step_sweep(heap, budget);
            let us = t0.elapsed().as_micros() as u64;
            self.observe_sweep_slice(budget, us);
            cycle_hist.record_us(us);
            sweep_slices += 1;
            if done {
                break;
            }
        }

        self.total_cycles_driven += 1;

        CycleRunSummary {
            mark_slices,
            sweep_slices,
            remark_us,
            total_cycle_us: cycle_start.elapsed().as_micros() as u64,
            live_objects: gc.live_in_cycle,
            freed_objects: gc.freed_in_cycle,
            cleanup_jobs: cleanup_jobs.len(),
            tricolor_violations: violations,
            p50_us: cycle_hist.p50_us(),
            p95_us: cycle_hist.p95_us(),
            p99_us: cycle_hist.p99_us(),
            max_slice_us: cycle_hist.max_us(),
            sla_compliance: cycle_hist.sla_compliance_ratio(self.config.hard_cap_slice_us),
        }
    }
}

// ============================================================================
// PART 4: DEEP INCREMENTAL TRI-COLOR GC & GENERATIONAL STRESS TEST SUITE
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::{FinCell, FinRegistry, Property, WeakKey};
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;

    fn alloc_ordinary(heap: &mut Heap) -> ObjRef {
        heap.alloc(Object::new(None, ObjectKind::Ordinary))
    }

    fn link_prop(heap: &mut Heap, parent: ObjRef, key: &str, child: ObjRef) {
        heap.insert_prop(parent, Rc::from(key), Property::data(Val::Object(child)));
    }

    #[test]
    fn incremental_gc_reclaims_large_cyclic_ring_and_preserves_rooted_cycle() {
        let mut heap = Heap::default();
        let mut gc = IncrementalGc::new();
        let mut ctrl = GcBudgetController::new(GcBudgetConfig {
            initial_mark_budget: 32,
            min_mark_budget: 16,
            max_mark_budget: 64,
            initial_sweep_budget: 64,
            min_sweep_budget: 32,
            max_sweep_budget: 128,
            ..Default::default()
        });

        // Build an unrooted 200-node cycle (must be completely reclaimed).
        let unrooted: Vec<ObjRef> = (0..200).map(|_| alloc_ordinary(&mut heap)).collect();
        for i in 0..unrooted.len() {
            link_prop(&mut heap, unrooted[i], "next", unrooted[(i + 1) % unrooted.len()]);
            link_prop(&mut heap, unrooted[i], "prev", unrooted[(i + unrooted.len() - 1) % unrooted.len()]);
        }

        // Build a rooted 50-node cycle (must completely survive).
        let rooted: Vec<ObjRef> = (0..50).map(|_| alloc_ordinary(&mut heap)).collect();
        for i in 0..rooted.len() {
            link_prop(&mut heap, rooted[i], "next", rooted[(i + 1) % rooted.len()]);
        }

        // Verify Tarjan cycle detector finds both cycles before GC.
        let cycles_before = detect_reference_cycles(&heap);
        assert_eq!(cycles_before.cycle_count, 2);
        assert_eq!(cycles_before.objects_in_cycles, 250);
        assert_eq!(cycles_before.largest_cycle_len, 200);

        let summary = ctrl.drive_incremental_cycle(&mut gc, &mut heap, &[rooted[0]], &[], true);
        assert_eq!(summary.tricolor_violations, 0);
        assert_eq!(summary.live_objects, 50);
        assert_eq!(summary.freed_objects, 200);
        assert!(summary.mark_slices >= 1);
        assert!(summary.sweep_slices >= 2);

        for &u in &unrooted {
            assert!(!heap.is_live(u), "unrooted cycle node should be freed");
        }
        for &r in &rooted {
            assert!(heap.is_live(r), "rooted cycle node must survive");
        }

        let cycles_after = detect_reference_cycles(&heap);
        assert_eq!(cycles_after.cycle_count, 1);
        assert_eq!(cycles_after.objects_in_cycles, 50);
    }

    #[test]
    fn write_barrier_preserves_white_subgraph_linked_to_black_parent_mid_mark() {
        let mut heap = Heap::default();
        let mut gc = IncrementalGc::new();
        let mut analyzer = WriteBarrierAnalyzer::new(NurseryConfig::default());

        let root = alloc_ordinary(&mut heap);
        let a = alloc_ordinary(&mut heap);
        let b = alloc_ordinary(&mut heap);
        let hidden_white_1 = alloc_ordinary(&mut heap);
        let hidden_white_2 = alloc_ordinary(&mut heap);
        link_prop(&mut heap, root, "a", a);
        link_prop(&mut heap, a, "b", b);
        link_prop(&mut heap, hidden_white_1, "leaf", hidden_white_2);

        analyzer.sync_with_heap(&heap);
        analyzer.set_generation(root, Generation::Old);

        // Start incremental cycle and scan only 1 object (`root` becomes Black, `a` becomes Gray).
        gc.begin_cycle(&mut heap);
        gc.shade_obj(root);
        let done = gc.step_mark(&mut heap, 1);
        assert!(!done);
        assert_eq!(gc.obj_colors[root.0 as usize], Color::Black);
        assert_eq!(gc.obj_colors[hidden_white_1.0 as usize], Color::White);

        // Mutator links `hidden_white_1` onto already-Black `root` during active marking!
        link_prop(&mut heap, root, "late", hidden_white_1);
        analyzer.on_write(root, hidden_white_1, Some(&mut gc));

        // Strong tri-color invariant must hold immediately: no Black -> White edge!
        assert!(audit_tri_color_invariant(&heap, &gc).is_empty());
        assert!(analyzer.stats.tricolor_black_to_white_hits >= 1);
        assert!(analyzer.stats.old_to_young_hits >= 1);

        // Finish marking, remark, and sweeping.
        while gc.phase == GcPhase::Marking {
            gc.step_mark(&mut heap, 2);
        }
        gc.finalize_remark(&mut heap);
        while gc.phase == GcPhase::Sweeping {
            gc.step_sweep(&mut heap, 4);
        }

        assert!(heap.is_live(root));
        assert!(heap.is_live(a));
        assert!(heap.is_live(b));
        assert!(heap.is_live(hidden_white_1), "write barrier must rescue white child");
        assert!(heap.is_live(hidden_white_2), "transitive child of rescued white must survive");
    }

    #[test]
    fn allocate_black_preserves_objects_allocated_mid_cycle() {
        let mut heap = Heap::default();
        let mut gc = IncrementalGc::new();

        let root = alloc_ordinary(&mut heap);
        let garbage = alloc_ordinary(&mut heap);

        gc.begin_cycle(&mut heap);
        gc.shade_obj(root);
        gc.step_mark(&mut heap, 1);

        // Allocate fresh objects mid-marking without linking them to `root`.
        let mid_alloc = alloc_ordinary(&mut heap);
        gc.on_alloc_obj(mid_alloc);

        while gc.phase == GcPhase::Marking {
            gc.step_mark(&mut heap, 8);
        }
        gc.finalize_remark(&mut heap);
        while gc.phase == GcPhase::Sweeping {
            gc.step_sweep(&mut heap, 8);
        }

        assert!(heap.is_live(root));
        assert!(heap.is_live(mid_alloc), "allocate-black object must survive active cycle");
        assert!(!heap.is_live(garbage), "unrooted pre-cycle garbage must be freed");
    }

    #[test]
    fn ephemeron_weakmap_weakset_weakref_and_finalization_registry() {
        let mut heap = Heap::default();
        let mut gc = IncrementalGc::new();

        let live_key = alloc_ordinary(&mut heap);
        let dead_key = alloc_ordinary(&mut heap);
        let live_val = alloc_ordinary(&mut heap);
        let dead_val = alloc_ordinary(&mut heap);

        let mut wm_map = HashMap::new();
        wm_map.insert(WeakKey::Obj(live_key), Val::Object(live_val));
        wm_map.insert(WeakKey::Obj(dead_key), Val::Object(dead_val));
        let wm = heap.alloc(Object::new(None, ObjectKind::WeakMap(wm_map)));

        let mut ws_set = HashSet::new();
        ws_set.insert(WeakKey::Obj(live_key));
        ws_set.insert(WeakKey::Obj(dead_key));
        let ws = heap.alloc(Object::new(None, ObjectKind::WeakSet(ws_set)));

        let wr_live = heap.alloc(Object::new(None, ObjectKind::WeakRef(Some(WeakKey::Obj(live_key)))));
        let wr_dead = heap.alloc(Object::new(None, ObjectKind::WeakRef(Some(WeakKey::Obj(dead_key)))));

        let cleanup_cb = alloc_ordinary(&mut heap);
        let fin_reg = heap.alloc(Object::new(
            None,
            ObjectKind::FinalizationRegistry(Box::new(FinRegistry {
                cleanup: Val::Object(cleanup_cb),
                cells: vec![
                    FinCell {
                        target: WeakKey::Obj(dead_key),
                        held: Val::str("dead-token"),
                        token: None,
                    },
                    FinCell {
                        target: WeakKey::Obj(live_key),
                        held: Val::str("live-token"),
                        token: None,
                    },
                ],
            })),
        ));

        let roots = [live_key, wm, ws, wr_live, wr_dead, fin_reg, cleanup_cb];
        gc.begin_cycle(&mut heap);
        for &r in &roots {
            gc.shade_obj(r);
        }
        while gc.phase == GcPhase::Marking {
            gc.step_mark(&mut heap, 2);
        }
        let jobs = gc.finalize_remark(&mut heap);
        while gc.phase == GcPhase::Sweeping {
            gc.step_sweep(&mut heap, 4);
        }

        // Live key's ephemeron value survives; dead key and its value are reclaimed.
        assert!(heap.is_live(live_key));
        assert!(heap.is_live(live_val));
        assert!(!heap.is_live(dead_key));
        assert!(!heap.is_live(dead_val));

        // WeakRef to dead_key was cleared to None; WeakRef to live_key retained.
        assert!(matches!(heap.get(wr_live).kind, ObjectKind::WeakRef(Some(WeakKey::Obj(k))) if k == live_key));
        assert!(matches!(heap.get(wr_dead).kind, ObjectKind::WeakRef(None)));

        // FinalizationRegistry fired exactly 1 cleanup job for `dead_key`.
        assert_eq!(jobs.len(), 1);
    }

    #[test]
    fn generational_nursery_promotion_card_table_and_missed_barrier_audit() {
        let mut heap = Heap::default();
        let mut analyzer = WriteBarrierAnalyzer::new(NurseryConfig {
            tenuring_threshold: 2,
            card_shift: 4, // 16 objects per card
            ..Default::default()
        });

        let old_parent = alloc_ordinary(&mut heap);
        analyzer.on_alloc(old_parent);
        analyzer.set_generation(old_parent, Generation::Old);

        let young_kept = alloc_ordinary(&mut heap);
        let young_dead = alloc_ordinary(&mut heap);
        analyzer.on_alloc(young_kept);
        analyzer.on_alloc(young_dead);

        // Link old_parent -> young_kept WITHOUT calling on_write first -> audit catches missed barrier!
        link_prop(&mut heap, old_parent, "child", young_kept);
        let missed = analyzer.verify_remembered_set(&heap);
        assert_eq!(missed, vec![(old_parent, young_kept)]);

        // Now record the write barrier properly -> audit passes with 0 misses.
        analyzer.on_write(old_parent, young_kept, None);
        assert!(analyzer.verify_remembered_set(&heap).is_empty());
        assert!(analyzer.card_table.is_dirty(old_parent));

        // Minor pass 1: young_kept reaches age 1 (Survivor), young_dead detected as dead.
        let r1 = analyzer.run_minor_promotion_pass(&heap, &[]);
        assert_eq!(r1.survivors, 1);
        assert_eq!(r1.promoted_to_old, 0);
        assert_eq!(r1.dead_young_detected, 1);
        assert_eq!(analyzer.generation_of(young_kept), Generation::Survivor);

        // Minor pass 2: young_kept reaches age 2 == tenuring_threshold -> promoted to Old!
        let r2 = analyzer.run_minor_promotion_pass(&heap, &[]);
        assert_eq!(r2.promoted_to_old, 1);
        assert_eq!(analyzer.generation_of(young_kept), Generation::Old);
        assert_eq!(r2.remset_edges_after, 0, "remset pruned once child promoted to Old");
    }

    #[test]
    fn pause_histogram_percentiles_and_census_fragmentation() {
        let mut hist = PauseHistogram::new(256);
        for v in 1..=100u64 {
            hist.record_us(v * 10); // 10, 20, ..., 1000 us
        }
        assert_eq!(hist.count(), 100);
        assert_eq!(hist.min_us(), 10);
        assert_eq!(hist.max_us(), 1_000);
        assert!((500..=510).contains(&hist.p50_us()));
        assert!((950..=960).contains(&hist.p95_us()));
        assert!((990..=1_000).contains(&hist.p99_us()));
        assert_eq!(hist.sla_compliance_ratio(1_000), 1.0);
        assert!((hist.sla_compliance_ratio(500) - 0.5).abs() < 0.02);

        // Test HeapCensus fragmentation on checkerboard free/live pattern.
        let mut heap = Heap::default();
        let mut gc = IncrementalGc::new();
        let mut kept = Vec::new();
        for i in 0..100 {
            let o = alloc_ordinary(&mut heap);
            if i % 2 == 0 {
                kept.push(o);
            }
        }
        let before = HeapCensus::capture(&heap);
        assert_eq!(before.live_objects, 100);
        assert_eq!(before.free_objects, 0);

        let mut ctrl = GcBudgetController::default();
        ctrl.drive_incremental_cycle(&mut gc, &mut heap, &kept, &[], true);

        let after = HeapCensus::capture(&heap);
        assert_eq!(after.live_objects, 50);
        assert_eq!(after.free_objects, 50);
        assert_eq!(after.free_runs.contiguous_runs, 50);
        assert_eq!(after.free_runs.largest_free_run, 1);
        assert!(after.free_runs.external_fragmentation_ratio > 0.95);

        let diff = before.diff(&after);
        assert_eq!(diff.live_objects_delta, -50);
        assert_eq!(diff.free_objects_delta, 50);
    }
}
