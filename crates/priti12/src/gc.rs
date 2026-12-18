//! Incremental Tri-Color Mark-Sweep Garbage Collector for `priti12`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Eliminates long stop-the-world pauses on large SPA heaps by splitting each GC cycle
//! into bounded micro-slices (`< 4 ms` target):
//! - **Tri-color invariant**:
//!   - `White`: not yet visited (reclaimed if still `White` after `Remark`).
//!   - `Gray`: reachable, queued on `gray_objs`/`gray_ctxs` to scan children.
//!   - `Black`: reachable and all children already shaded at least `Gray`.
//! - **Dijkstra insertion write barrier**: whenever a `Black` container stores a reference
//!   to a `White` object during `Marking`, the child is immediately shaded `Gray` so the
//!   strong tri-color invariant holds across mutator interleaving.
//! - **Allocate-black**: any object or context allocated while a cycle is active is shaded
//!   `Black` immediately so freshly allocated graphs survive the current cycle.
//! - **Bounded incremental sweep**: reclaims unmarked slots in chunks (`SWEEP_SLICE_SLOTS`)
//!   between script ticks, with full ephemeron (`WeakMap`/`WeakSet`/`WeakRef`/`FinalizationRegistry`)
//!   resolution during the final `Remark` phase.

use std::time::Instant;

use crate::heap::{CtxRef, DICT_SHAPE, Heap, IterState, ObjRef, ObjectKind, PromiseHelperKind, Slot};
use crate::value::Val;

/// Default objects scanned per incremental mark slice (keeps pauses well under 2 ms).
pub const DEFAULT_MARK_SLICE: usize = 2_048;
/// Default arena slots swept per incremental sweep slice.
pub const DEFAULT_SWEEP_SLICE: usize = 4_096;

/// Tri-color marking state for each arena entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Color {
    White = 0,
    Gray = 1,
    Black = 2,
}

/// Phase of an incremental GC cycle.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GcPhase {
    Idle,
    Marking,
    Remark,
    Sweeping,
}

/// Runtime GC pause & throughput telemetry.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct GcStats {
    pub completed_cycles: u64,
    pub incremental_mark_slices: u64,
    pub incremental_sweep_slices: u64,
    pub write_barrier_hits: u64,
    pub total_objects_freed: u64,
    pub total_contexts_freed: u64,
    pub last_slice_us: u64,
    pub max_slice_us: u64,
}

/// Persistent incremental tri-color GC state attached to [`crate::vm::Vm`].
#[derive(Debug)]
pub struct IncrementalGc {
    pub phase: GcPhase,
    pub obj_colors: Vec<Color>,
    pub ctx_colors: Vec<Color>,
    pub gray_objs: Vec<ObjRef>,
    pub gray_ctxs: Vec<CtxRef>,
    /// Weak containers discovered during marking; finalized atomically in `Remark`.
    pub weak_maps: Vec<ObjRef>,
    pub weak_sets: Vec<ObjRef>,
    pub weak_refs: Vec<ObjRef>,
    pub fin_regs: Vec<ObjRef>,
    /// Current sweep cursor into `heap.objects` and `heap.contexts`.
    pub sweep_obj_cursor: usize,
    pub sweep_ctx_cursor: usize,
    pub live_in_cycle: usize,
    pub freed_in_cycle: u64,
    pub stats: GcStats,
}

impl Default for IncrementalGc {
    fn default() -> Self {
        Self::new()
    }
}

impl IncrementalGc {
    pub fn new() -> Self {
        Self {
            phase: GcPhase::Idle,
            obj_colors: Vec::new(),
            ctx_colors: Vec::new(),
            gray_objs: Vec::with_capacity(512),
            gray_ctxs: Vec::with_capacity(128),
            weak_maps: Vec::new(),
            weak_sets: Vec::new(),
            weak_refs: Vec::new(),
            fin_regs: Vec::new(),
            sweep_obj_cursor: 0,
            sweep_ctx_cursor: 0,
            live_in_cycle: 0,
            freed_in_cycle: 0,
            stats: GcStats::default(),
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.phase != GcPhase::Idle
    }

    /// Starts a fresh incremental mark-sweep cycle from `Idle`, resizing color tables to
    /// cover the current heap and clearing worklists. Caller immediately shades roots via
    /// [`Self::shade_obj`] / [`Self::shade_ctx`].
    pub fn begin_cycle(&mut self, heap: &mut Heap) {
        self.obj_colors.clear();
        self.obj_colors.resize(heap.objects.len(), Color::White);
        self.ctx_colors.clear();
        self.ctx_colors.resize(heap.contexts.len(), Color::White);
        self.gray_objs.clear();
        self.gray_ctxs.clear();
        self.weak_maps.clear();
        self.weak_sets.clear();
        self.weak_refs.clear();
        self.fin_regs.clear();
        self.sweep_obj_cursor = 0;
        self.sweep_ctx_cursor = 0;
        self.live_in_cycle = 0;
        self.freed_in_cycle = 0;
        heap.clear_gc_dirty();
        heap.gc_barrier_active = true;
        self.phase = GcPhase::Marking;
    }

    /// Shades an object `Gray` if it is currently `White`.
    #[inline]
    pub fn shade_obj(&mut self, o: ObjRef) {
        let idx = o.0 as usize;
        if idx >= self.obj_colors.len() {
            // Allocated during an active cycle: treat as Black (survives this cycle).
            return;
        }
        if self.obj_colors[idx] == Color::White {
            self.obj_colors[idx] = Color::Gray;
            self.gray_objs.push(o);
        }
    }

    /// Shades a closure context `Gray` if it is currently `White`.
    #[inline]
    pub fn shade_ctx(&mut self, c: CtxRef) {
        let idx = c.0 as usize;
        if idx >= self.ctx_colors.len() {
            return;
        }
        if self.ctx_colors[idx] == Color::White {
            self.ctx_colors[idx] = Color::Gray;
            self.gray_ctxs.push(c);
        }
    }

    #[inline]
    pub(crate) fn shade_val(&mut self, v: &Val) {
        if let Val::Object(o) = v {
            self.shade_obj(*o);
        }
    }

    #[inline]
    pub(crate) fn shade_slot(&mut self, s: &Slot) {
        match s {
            Slot::Data(v) => self.shade_val(v),
            Slot::Accessor { get, set } => {
                if let Some(g) = get {
                    self.shade_obj(*g);
                }
                if let Some(st) = set {
                    self.shade_obj(*st);
                }
            }
        }
    }

    /// Dijkstra insertion write barrier: if `parent` is already `Black` during incremental
    /// marking and receives a pointer to a `White` `child`, shade `child` `Gray`.
    #[inline]
    pub fn write_barrier_obj(&mut self, parent: ObjRef, child: ObjRef) {
        if self.phase != GcPhase::Marking {
            return;
        }
        let pidx = parent.0 as usize;
        let cidx = child.0 as usize;
        if pidx < self.obj_colors.len()
            && cidx < self.obj_colors.len()
            && self.obj_colors[pidx] == Color::Black
            && self.obj_colors[cidx] == Color::White
        {
            self.obj_colors[cidx] = Color::Gray;
            self.gray_objs.push(child);
            self.stats.write_barrier_hits += 1;
        }
    }

    /// Ensures newly allocated objects during an active GC cycle are marked `Black`.
    #[inline]
    pub fn on_alloc_obj(&mut self, o: ObjRef) {
        if self.phase == GcPhase::Idle {
            return;
        }
        let idx = o.0 as usize;
        if idx >= self.obj_colors.len() {
            self.obj_colors.resize(idx + 1, Color::Black);
        } else {
            self.obj_colors[idx] = Color::Black;
        }
    }

    #[inline]
    pub fn on_alloc_ctx(&mut self, c: CtxRef) {
        if self.phase == GcPhase::Idle {
            return;
        }
        let idx = c.0 as usize;
        if idx >= self.ctx_colors.len() {
            self.ctx_colors.resize(idx + 1, Color::Black);
        } else {
            self.ctx_colors[idx] = Color::Black;
        }
    }

    /// Scans at most `budget` gray objects/contexts in one incremental mark slice.
    /// Returns `true` when the gray worklists are completely drained (ready for `Remark`).
    pub fn step_mark(&mut self, heap: &Heap, budget: usize) -> bool {
        let t0 = Instant::now();
        let mut scanned = 0usize;

        while scanned < budget {
            if let Some(o) = self.gray_objs.pop() {
                let idx = o.0 as usize;
                if idx < self.obj_colors.len() {
                    self.obj_colors[idx] = Color::Black;
                }
                self.scan_object(heap, o);
                scanned += 1;
            } else if let Some(c) = self.gray_ctxs.pop() {
                let idx = c.0 as usize;
                if idx < self.ctx_colors.len() {
                    self.ctx_colors[idx] = Color::Black;
                }
                self.scan_context(heap, c);
                scanned += 1;
            } else {
                break;
            }
        }

        self.stats.incremental_mark_slices += 1;
        let us = t0.elapsed().as_micros() as u64;
        self.stats.last_slice_us = us;
        self.stats.max_slice_us = self.stats.max_slice_us.max(us);

        let done = self.gray_objs.is_empty() && self.gray_ctxs.is_empty();
        if done && self.phase == GcPhase::Marking {
            self.phase = GcPhase::Remark;
        }
        done
    }

    fn scan_context(&mut self, heap: &Heap, c: CtxRef) {
        let Some(ctx) = heap.contexts.get(c.0 as usize) else {
            return;
        };
        if ctx.free {
            return;
        }
        if let Some(p) = ctx.parent {
            self.shade_ctx(p);
        }
        if let Some(w) = ctx.with_obj {
            self.shade_obj(w);
        }
        if let Some(d) = ctx.dyn_obj {
            self.shade_obj(d);
        }
        for v in &ctx.slots {
            self.shade_val(v);
        }
    }

    fn scan_object(&mut self, heap: &Heap, o: ObjRef) {
        let Some(obj) = heap.objects.get(o.0 as usize) else {
            return;
        };
        if matches!(obj.kind, ObjectKind::Free) {
            return;
        }
        if let Some(p) = obj.proto {
            self.shade_obj(p);
        }
        for s in &obj.slots {
            self.shade_slot(s);
        }
        if let Some(dict) = &obj.dict {
            for (_, p) in dict.iter() {
                self.shade_slot(&p.slot);
            }
        }
        if let Some(syms) = &obj.symbols {
            for (_, p) in syms.iter() {
                self.shade_slot(&p.slot);
            }
        }
        if let Some(privs) = &obj.private {
            for s in privs.values() {
                self.shade_slot(s);
            }
        }
        if let Some(am) = &obj.arg_map {
            self.shade_ctx(am.ctx);
        }

        match &obj.kind {
            ObjectKind::Array(elems) => {
                for v in elems {
                    self.shade_val(v);
                }
            }
            ObjectKind::Closure { ctx, this, home, field_init, arrow_env, .. } => {
                if let Some(c) = ctx {
                    self.shade_ctx(*c);
                }
                if let Some(o) = arrow_env {
                    self.shade_obj(*o);
                }
                if let Some(t) = this {
                    self.shade_val(t);
                }
                if let Some(h) = home {
                    self.shade_obj(*h);
                }
                if let Some(fi) = field_init {
                    self.shade_obj(*fi);
                }
            }
            ObjectKind::WrappedFunction(target) => self.shade_obj(*target),
            ObjectKind::Bound { target, this, args } => {
                self.shade_obj(*target);
                self.shade_val(this);
                for a in args {
                    self.shade_val(a);
                }
            }
            ObjectKind::Map(m) => {
                for (k, v) in m.iter() {
                    self.shade_val(k);
                    self.shade_val(v);
                }
            }
            ObjectKind::Set(s) => {
                for v in s.iter() {
                    self.shade_val(v);
                }
            }
            ObjectKind::WeakMap(_) => self.weak_maps.push(o),
            ObjectKind::WeakSet(_) => self.weak_sets.push(o),
            ObjectKind::WeakRef(_) => self.weak_refs.push(o),
            ObjectKind::FinalizationRegistry(reg) => {
                self.shade_val(&reg.cleanup);
                for cell in &reg.cells {
                    self.shade_val(&cell.held);
                }
                self.fin_regs.push(o);
            }
            ObjectKind::Iterator(st) => match st {
                IterState::Array { target, .. }
                | IterState::Indexed { target, .. }
                | IterState::Collection { target, .. }
                | IterState::AsyncFromSync(target) => self.shade_obj(*target),
                IterState::Keys { obj: Some(t), .. } => self.shade_obj(*t),
                IterState::Script { iterator, next } => {
                    self.shade_val(iterator);
                    self.shade_val(next);
                }
                IterState::RegExpString { matcher, .. } => self.shade_val(matcher),
                _ => {}
            },
            ObjectKind::IterHelper { data: Some(d), .. } => {
                d.for_each_val(|v| self.shade_val(v));
            }
            ObjectKind::DisposeCapability(c) => {
                c.for_each_val(|v| self.shade_val(v));
            }
            ObjectKind::DisposableStack { resources, .. } => {
                for r in resources {
                    self.shade_val(&r.value);
                    self.shade_val(&r.method);
                }
            }
            ObjectKind::WrapForValidIter(r) => {
                self.shade_val(&r.iter);
                self.shade_val(&r.next);
            }
            ObjectKind::Promise(pd) => {
                self.shade_val(&pd.value);
                for rx in &pd.reactions {
                    if let Some(v) = &rx.on_fulfilled {
                        self.shade_val(v);
                    }
                    if let Some(v) = &rx.on_rejected {
                        self.shade_val(v);
                    }
                    if let Some(n) = &rx.next {
                        n.for_each_val(|v| self.shade_val(v));
                    }
                    if let Some(a) = rx.async_resume {
                        self.shade_obj(a);
                    }
                }
            }
            ObjectKind::PromiseResolver { promise, .. } => self.shade_obj(*promise),
            ObjectKind::PromiseHelper(kind) => match kind {
                PromiseHelperKind::Finally { on_finally, ctor, .. } => {
                    self.shade_val(on_finally);
                    self.shade_val(ctor);
                }
                PromiseHelperKind::ReturnValue(v) | PromiseHelperKind::ThrowValue(v) => {
                    self.shade_val(v);
                }
                PromiseHelperKind::CapabilityExecutor(slot) => {
                    let s = slot.borrow();
                    self.shade_val(&s.0);
                    self.shade_val(&s.1);
                }
                PromiseHelperKind::AllElement { values, cap, keys, .. }
                | PromiseHelperKind::AllSettledElement { values, cap, keys, .. } => {
                    self.shade_obj(*values);
                    if let Some(k) = keys {
                        self.shade_obj(*k);
                    }
                    cap.for_each_val(|v| self.shade_val(v));
                }
                PromiseHelperKind::AnyReject { errors, cap, .. } => {
                    self.shade_obj(*errors);
                    cap.for_each_val(|v| self.shade_val(v));
                }
                PromiseHelperKind::WrapIterResult(_) | PromiseHelperKind::ModuleAsync { .. } => {}
                PromiseHelperKind::AsyncDisposeStep { cap, .. } => self.shade_obj(*cap),
                PromiseHelperKind::CloseSyncIterator(it) => self.shade_val(it),
                PromiseHelperKind::AsyncGenReturn { generator, .. } => self.shade_obj(*generator),
                PromiseHelperKind::FromAsync { st, .. } => {
                    st.borrow().for_each_val(|v| self.shade_val(v));
                }
            },
            ObjectKind::Generator(gd) => {
                if let Some(p) = gd.async_promise {
                    self.shade_obj(p);
                }
                if let Some(p) = gd.active_promise {
                    self.shade_obj(p);
                }
                for req in &gd.async_queue {
                    self.shade_val(&req.arg);
                    self.shade_obj(req.promise);
                }
                if let Some(sf) = &gd.frame {
                    self.shade_val(&sf.this);
                    if let Some(c) = sf.ctx {
                        self.shade_ctx(c);
                    }
                    for a in &sf.args {
                        self.shade_val(a);
                    }
                    for o in [sf.callee, sf.home, sf.new_target, sf.this_cell].into_iter().flatten() {
                        self.shade_obj(o);
                    }
                    for h in &sf.handlers {
                        if let Some(c) = h.ctx {
                            self.shade_ctx(c);
                        }
                    }
                    for v in &sf.saved_stack {
                        self.shade_val(v);
                    }
                }
                for v in &gd.stack_buf {
                    self.shade_val(v);
                }
            }
            ObjectKind::TypedArray { buffer, .. } | ObjectKind::DataView { buffer, .. } => {
                self.shade_obj(*buffer);
            }
            ObjectKind::Proxy(pd) => {
                self.shade_obj(pd.target);
                self.shade_obj(pd.handler);
            }
            _ => {}
        }
    }

    /// Runs ephemeron fixpoint tracing for `WeakMap` and `FinalizationRegistry` during `Remark`,
    /// returning any `(cleanup_callback, held_value)` jobs to schedule on the VM microtask queue.
    pub(crate) fn finalize_remark(&mut self, heap: &mut Heap) -> Vec<(Val, Val)> {
        // 0. Scan again every object/context allocated or written while marking ran.
        self.absorb_dirty(heap);
        // 1. Drain any remaining gray objects from write barriers or root re-scan.
        while !self.gray_objs.is_empty() || !self.gray_ctxs.is_empty() {
            self.step_mark(heap, usize::MAX);
        }

        // 2. Ephemeron fixpoint: if a WeakMap key is reachable (non-White), trace its value!
        loop {
            let before_gray = self.gray_objs.len() + self.gray_ctxs.len();
            let wms = self.weak_maps.clone();
            for wm in wms {
                let mut to_shade = Vec::new();
                if let Some(obj) = heap.objects.get(wm.0 as usize)
                    && let ObjectKind::WeakMap(entries) = &obj.kind
                {
                    for (k, v) in entries {
                        let key_alive = match k {
                            crate::heap::WeakKey::Obj(ko) => self.is_marked(*ko),
                            crate::heap::WeakKey::Sym(_) => true,
                        };
                        if key_alive && let Val::Object(vo) = v && !self.is_marked(*vo) {
                            to_shade.push(*vo);
                        }
                    }
                }
                for vo in to_shade {
                    self.shade_obj(vo);
                }
            }
            if self.gray_objs.len() + self.gray_ctxs.len() == before_gray {
                break;
            }
            while !self.gray_objs.is_empty() || !self.gray_ctxs.is_empty() {
                self.step_mark(heap, usize::MAX);
            }
        }

        // 3. Prune dead weak entries & collect FinalizationRegistry callbacks.
        for &wm in &self.weak_maps {
            if let Some(obj) = heap.objects.get_mut(wm.0 as usize)
                && let ObjectKind::WeakMap(entries) = &mut obj.kind
            {
                entries.retain(|k, _| match k {
                    crate::heap::WeakKey::Obj(ko) => {
                        self.obj_colors.get(ko.0 as usize).copied().unwrap_or(Color::Black)
                            != Color::White
                    }
                    crate::heap::WeakKey::Sym(_) => true,
                });
            }
        }
        for &ws in &self.weak_sets {
            if let Some(obj) = heap.objects.get_mut(ws.0 as usize)
                && let ObjectKind::WeakSet(set) = &mut obj.kind
            {
                set.retain(|k| match k {
                    crate::heap::WeakKey::Obj(ko) => {
                        self.obj_colors.get(ko.0 as usize).copied().unwrap_or(Color::Black)
                            != Color::White
                    }
                    crate::heap::WeakKey::Sym(_) => true,
                });
            }
        }
        for &wr in &self.weak_refs {
            if let Some(obj) = heap.objects.get_mut(wr.0 as usize)
                && let ObjectKind::WeakRef(slot) = &mut obj.kind
                && let Some(crate::heap::WeakKey::Obj(t)) = *slot
                && self.obj_colors.get(t.0 as usize).copied().unwrap_or(Color::Black) == Color::White
            {
                *slot = None;
            }
        }

        let mut cleanup_jobs = Vec::new();
        for &fr in &self.fin_regs {
            if let Some(obj) = heap.objects.get_mut(fr.0 as usize)
                && let ObjectKind::FinalizationRegistry(reg) = &mut obj.kind
            {
                let cleanup = reg.cleanup.clone();
                let mut dead = Vec::new();
                reg.cells.retain_mut(|cell| {
                    if let Some(crate::heap::WeakKey::Obj(tok)) = cell.token
                        && self.obj_colors.get(tok.0 as usize).copied().unwrap_or(Color::Black)
                            == Color::White
                    {
                        cell.token = None;
                    }
                    let alive = match cell.target {
                        crate::heap::WeakKey::Obj(t) => {
                            self.obj_colors.get(t.0 as usize).copied().unwrap_or(Color::Black)
                                != Color::White
                        }
                        crate::heap::WeakKey::Sym(_) => true,
                    };
                    if alive {
                        true
                    } else {
                        dead.push(std::mem::replace(&mut cell.held, Val::Undefined));
                        false
                    }
                });
                for held in dead {
                    cleanup_jobs.push((cleanup.clone(), held));
                }
            }
        }

        self.sweep_obj_cursor = 0;
        self.sweep_ctx_cursor = 0;
        self.phase = GcPhase::Sweeping;
        cleanup_jobs
    }

    /// Takes what the heap recorded since the last slice (see `Heap::gc_note_obj`).
    /// While marking, each recorded object or context is queued to be scanned again, so a
    /// reference stored into an already scanned object is still found. While sweeping,
    /// each is kept, because only live code can have allocated or written it.
    pub fn absorb_dirty(&mut self, heap: &mut Heap) {
        let (objs, ctxs) = heap.take_gc_dirty();
        if objs.is_empty() && ctxs.is_empty() {
            return;
        }
        self.stats.write_barrier_hits += (objs.len() + ctxs.len()) as u64;
        match self.phase {
            GcPhase::Idle => {}
            GcPhase::Marking | GcPhase::Remark => {
                for o in objs {
                    let i = o.0 as usize;
                    if i >= self.obj_colors.len() {
                        self.obj_colors.resize(i + 1, Color::White);
                    }
                    self.obj_colors[i] = Color::Gray;
                    self.gray_objs.push(o);
                }
                for c in ctxs {
                    let i = c.0 as usize;
                    if i >= self.ctx_colors.len() {
                        self.ctx_colors.resize(i + 1, Color::White);
                    }
                    self.ctx_colors[i] = Color::Gray;
                    self.gray_ctxs.push(c);
                }
            }
            GcPhase::Sweeping => {
                for o in objs {
                    if let Some(c) = self.obj_colors.get_mut(o.0 as usize) {
                        *c = Color::Black;
                    }
                }
                for c in ctxs {
                    if let Some(col) = self.ctx_colors.get_mut(c.0 as usize) {
                        *col = Color::Black;
                    }
                }
            }
        }
    }

    /// Drops a running cycle without freeing anything (a full collection is about to run
    /// and decides liveness by itself).
    pub fn abort_cycle(&mut self, heap: &mut Heap) {
        self.gray_objs.clear();
        self.gray_ctxs.clear();
        self.weak_maps.clear();
        self.weak_sets.clear();
        self.weak_refs.clear();
        self.fin_regs.clear();
        heap.gc_barrier_active = false;
        heap.clear_gc_dirty();
        self.phase = GcPhase::Idle;
    }

    #[inline]
    pub fn is_marked(&self, o: ObjRef) -> bool {
        self.obj_colors.get(o.0 as usize).copied().unwrap_or(Color::Black) != Color::White
    }

    /// Sweeps at most `budget` arena slots back onto `heap`'s free lists.
    /// Returns `true` when the entire sweep finishes and the GC transitions back to `Idle`.
    pub fn step_sweep(&mut self, heap: &mut Heap, budget: usize) -> bool {
        let t0 = Instant::now();
        let mut work = 0usize;

        let obj_limit = self.obj_colors.len().min(heap.objects.len());
        while self.sweep_obj_cursor < obj_limit && work < budget {
            let i = self.sweep_obj_cursor;
            self.sweep_obj_cursor += 1;
            work += 1;
            if self.obj_colors[i] != Color::White {
                self.live_in_cycle += 1;
            } else if !matches!(heap.objects[i].kind, ObjectKind::Free) {
                let obj = &mut heap.objects[i];
                obj.proto = None;
                obj.shape = DICT_SHAPE;
                if obj.slots.capacity() <= 16 {
                    obj.slots.clear();
                } else {
                    obj.slots = Vec::new();
                }
                obj.dict = None;
                obj.symbols = None;
                obj.kind = ObjectKind::Free;
                obj.extensible = false;
                obj.is_proto = false;
                obj.private = None;
                obj.arg_map = None;
                heap.free_objects.push(i as u32);
                self.freed_in_cycle += 1;
                self.stats.total_objects_freed += 1;
            }
        }

        let ctx_limit = self.ctx_colors.len().min(heap.contexts.len());
        while self.sweep_ctx_cursor < ctx_limit && work < budget {
            let i = self.sweep_ctx_cursor;
            self.sweep_ctx_cursor += 1;
            work += 1;
            if self.ctx_colors[i] == Color::White && !heap.contexts[i].free {
                heap.contexts[i].slots.clear();
                heap.contexts[i].parent = None;
                heap.contexts[i].free = true;
                heap.free_contexts.push(i as u32);
                self.stats.total_contexts_freed += 1;
            }
        }

        self.stats.incremental_sweep_slices += 1;
        let us = t0.elapsed().as_micros() as u64;
        self.stats.last_slice_us = us;
        self.stats.max_slice_us = self.stats.max_slice_us.max(us);

        if self.sweep_obj_cursor >= obj_limit && self.sweep_ctx_cursor >= ctx_limit {
            // Count any objects allocated after `begin_cycle` (beyond `obj_limit`).
            for i in obj_limit..heap.objects.len() {
                if !matches!(heap.objects[i].kind, ObjectKind::Free) {
                    self.live_in_cycle += 1;
                }
            }
            heap.live_objects = self.live_in_cycle;
            heap.allocs_since_gc = 0;
            heap.gc_threshold = (self.live_in_cycle * 3).max(32_768);
            heap.gc_collections += 1;
            heap.gc_freed_objects += self.freed_in_cycle;
            heap.proto_epoch = heap.proto_epoch.wrapping_add(1);
            heap.gc_barrier_active = false;
            heap.clear_gc_dirty();
            self.stats.completed_cycles += 1;
            self.phase = GcPhase::Idle;
            true
        } else {
            false
        }
    }
}
