//! ES module records and the module graph (ECMA-262 §16.2.1.5 - §16.2.1.6).
//!
//! Importing a module runs the spec's three phases over the whole graph:
//!
//! * **Load**: every module reachable through static `import` / `export ... from`
//!   declarations is fetched (through the embedder's [`crate::ModuleHost`]), parsed and
//!   compiled once per realm and URL. A syntax error anywhere fails the import before
//!   any module runs.
//! * **Link** (InnerModuleLinking): a depth-first walk that checks every import and
//!   indirect export with ResolveExport, so a missing, circular or ambiguous name is a
//!   `SyntaxError` before evaluation, and runs each module's InitializeEnvironment:
//!   hoisted functions exist and namespaces are wired up before any module body runs.
//! * **Evaluate** (InnerModuleEvaluation): a depth-first walk that runs each module
//!   body after its dependencies, with the asynchronous algorithm for top-level
//!   `await` (ExecuteAsyncModule, AsyncModuleExecutionFulfilled / Rejected and
//!   GatherAvailableAncestors), so a module waits for exactly its async dependencies.
//!
//! The compiler gives each module a generator-shaped module function (see
//! `Compiler::module`): one resumption runs InitializeEnvironment, the next runs the
//! body. Records live in one append-only table, so a record's index stays valid across
//! realms and garbage collections.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use crate::bytecode::FunctionCode;
use crate::heap::{Capability, ObjRef, Object, ObjectKind, PromiseHelperKind, PromiseReaction, PromiseState, Property, Slot};
use crate::value::Val;
use crate::vm::{GenResume, Vm};

/// An ImportEntry Record: `import { name as x } from requests[request]`, or a namespace
/// import (`import * as x`) when `name` is `None`. The local binding `x` lives in the
/// module function itself, so the record only keeps what linking checks.
#[derive(Clone, Debug)]
pub(crate) struct ImportEntry {
    pub request: usize,
    pub name: Option<Rc<str>>,
}

/// An indirect ExportEntry Record: `export { import as export } from requests[request]`,
/// or `export * as export from ...` when `import` is `None`.
#[derive(Clone, Debug)]
pub(crate) struct IndirectExport {
    pub export: Rc<str>,
    pub request: usize,
    pub import: Option<Rc<str>>,
}

/// What a module request asks for, from its `with { type: ... }` attribute: script code,
/// or a synthetic module whose `default` export is the resource as JSON, text or bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ModuleType {
    #[default]
    JavaScript,
    Json,
    /// `with { type: 'text' }` (the import-text proposal): the source as a string.
    Text,
    /// `with { type: 'bytes' }` (the import-bytes proposal): a Uint8Array over an
    /// immutable ArrayBuffer holding the resource's bytes.
    Bytes,
}

impl ModuleType {
    /// The type the attributes of an import ask for. Without a `type` (or with one this
    /// engine does not know) the module is JavaScript, as before.
    pub(crate) fn from_attributes(attrs: &[(String, String)]) -> Self {
        match attrs.iter().find(|(k, _)| k == "type").map(|(_, v)| v.as_str()) {
            Some("json") => ModuleType::Json,
            Some("text") => ModuleType::Text,
            Some("bytes") => ModuleType::Bytes,
            _ => ModuleType::JavaScript,
        }
    }
}

/// The static part of a Source Text Module Record, produced by the compiler.
#[derive(Clone, Debug, Default)]
pub(crate) struct ModuleInfo {
    /// [[RequestedModules]]: specifiers in source order, without duplicates.
    pub requests: Vec<Rc<str>>,
    /// The phase of each request: `true` for `import defer`.
    pub deferred: Vec<bool>,
    /// The type each request asks for (`with { type: ... }`).
    pub types: Vec<ModuleType>,
    pub imports: Vec<ImportEntry>,
    /// [[LocalExportEntries]] as `(export name, local binding name)`.
    pub local_exports: Vec<(Rc<str>, Rc<str>)>,
    pub indirect_exports: Vec<IndirectExport>,
    /// [[StarExportEntries]]: requests of `export * from`.
    pub star_exports: Vec<usize>,
    /// [[HasTLA]].
    pub has_tla: bool,
}

/// [[Status]] of a Cyclic Module Record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModStatus {
    Unlinked,
    Linking,
    Linked,
    Evaluating,
    EvaluatingAsync,
    Evaluated,
}

pub(crate) struct ModuleRecord {
    pub url: Rc<str>,
    pub code: Rc<FunctionCode>,
    pub info: Rc<ModuleInfo>,
    pub status: ModStatus,
    /// The loaded module of each request, filled once the whole graph is loaded.
    pub deps: Vec<usize>,
    /// Holds one getter per exported local binding, keyed by the binding's name.
    pub env: Option<ObjRef>,
    /// The suspended module function between InitializeEnvironment and evaluation.
    pub body_gen: Option<ObjRef>,
    /// The module namespace object, once requested.
    pub ns: Option<ObjRef>,
    pub ns_filled: bool,
    /// The deferred namespace object (`import defer * as ns`), once requested.
    pub deferred_ns: Option<ObjRef>,
    /// [[EvaluationError]].
    pub error: Option<Val>,
    pub dfs_index: usize,
    pub dfs_ancestor: usize,
    /// [[CycleRoot]].
    pub cycle_root: usize,
    /// [[AsyncEvaluation]] is true; `async_order` keeps the order it became true in.
    pub async_eval: bool,
    pub async_order: u64,
    /// [[PendingAsyncDependencies]].
    pub pending_deps: usize,
    /// [[AsyncParentModules]].
    pub async_parents: Vec<usize>,
    /// [[TopLevelCapability]] (a promise of the intrinsic %Promise%).
    pub top_cap: Option<ObjRef>,
}

/// All module records of all realms.
#[derive(Default)]
pub(crate) struct ModuleGraph {
    pub records: Vec<ModuleRecord>,
    pub(crate) by_url: HashMap<(u16, Rc<str>, ModuleType), usize>,
    async_counter: u64,
    /// Namespaces created while their module was still linking; filled once linked.
    pending_ns: Vec<usize>,
    /// The module of each deferred namespace whose module has not evaluated yet.
    deferred_of: HashMap<ObjRef, usize>,
}

impl ModuleGraph {
    /// Every heap reference the records hold, for the garbage collector.
    pub(crate) fn for_each_root(&self, mut f: impl FnMut(&Val)) {
        for r in &self.records {
            for o in [r.env, r.body_gen, r.ns, r.deferred_ns, r.top_cap]
                .into_iter()
                .flatten()
            {
                f(&Val::Object(o));
            }
            if let Some(e) = &r.error {
                f(e);
            }
        }
    }
}

/// The result of ResolveExport (§16.2.1.6.3).
#[derive(Clone, Debug)]
enum Resolution {
    /// ResolvedBinding { [[Module]], [[BindingName]]: a local binding }.
    Binding(usize, Rc<str>),
    /// ResolvedBinding { [[Module]], [[BindingName]]: NAMESPACE }.
    Namespace(usize),
    /// null: not found, or found only through a cycle.
    NotFound,
    Ambiguous,
}

impl Vm {
    fn rec(&self, m: usize) -> &ModuleRecord {
        &self.modules.records[m]
    }

    fn rec_mut(&mut self, m: usize) -> &mut ModuleRecord {
        &mut self.modules.records[m]
    }

    /// The module URL `specifier` names, as seen from `referrer`.
    pub(crate) fn resolve_module_url(&self, referrer: Option<&str>, specifier: &str) -> Rc<str> {
        match self.module_host.as_ref().and_then(|h| h.resolve(referrer, specifier)) {
            Some(url) => Rc::from(url.as_str()),
            None => crate::vm::resolve_module_specifier(referrer, specifier),
        }
    }

    // -----------------------------------------------------------------------
    // Loading

    /// The record of the module at `url` in the current realm, fetching, parsing and
    /// compiling it the first time.
    fn module_record_for(&mut self, url: &Rc<str>, specifier: &str, ty: ModuleType) -> Result<usize, Val> {
        let realm = self.heap.cur_realm;
        if let Some(&m) = self.modules.by_url.get(&(realm, Rc::clone(url), ty)) {
            return Ok(m);
        }
        if ty == ModuleType::Bytes {
            let bytes = self.fetch_module_bytes(url, specifier)?;
            let value = self.immutable_uint8_array(bytes)?;
            return self.synthetic_default_module(url, value, ty);
        }
        let src = match self.module_sources.get(url).cloned() {
            Some(src) => src,
            None => match self.module_host.clone() {
                Some(h) => {
                    // Waiting on the network is not script time: move the deadline on by
                    // however long the fetch took, so a page importing thirty modules
                    // (archive.org) is not killed by its own download time.
                    let started = Instant::now();
                    let res = h.fetch(url);
                    if let Some(d) = self.deadline.as_mut() {
                        *d += started.elapsed();
                    }
                    match res {
                        Ok(text) => Rc::from(text.as_str()),
                        Err(e) => return Err(self.type_error_v(&format!("Failed to load module '{url}': {e}"))),
                    }
                }
                None => return Err(self.type_error_v(&format!("Cannot find module '{specifier}' (resolved '{url}')"))),
            },
        };
        match ty {
            ModuleType::Json => return self.json_module_record(url, &src, ty),
            ModuleType::Text => return self.synthetic_default_module(url, Val::String(src), ty),
            // An import without a type of a `.json` URL is a JSON module, as it always was here.
            ModuleType::JavaScript if url.ends_with(".json") => return self.json_module_record(url, &src, ty),
            _ => {}
        }
        let program = match crate::parser::parse_module(&src) {
            Ok(p) => p,
            Err(e) => return Err(self.syntax_error_v(&e.to_string())),
        };
        let (code, info) = match crate::compiler::compile_module_record(&program, url, Rc::clone(&src)) {
            Ok(c) => c,
            Err(e) => return Err(self.syntax_error_v(&e.to_string())),
        };
        let m = self.modules.records.len();
        self.modules.records.push(ModuleRecord {
            url: Rc::clone(url),
            code,
            info: Rc::new(info),
            status: ModStatus::Unlinked,
            deps: Vec::new(),
            env: None,
            body_gen: None,
            ns: None,
            ns_filled: false,
            deferred_ns: None,
            error: None,
            dfs_index: 0,
            dfs_ancestor: 0,
            cycle_root: m,
            async_eval: false,
            async_order: 0,
            pending_deps: 0,
            async_parents: Vec::new(),
            top_cap: None,
        });
        self.modules.by_url.insert((realm, Rc::clone(url), ty), m);
        Ok(m)
    }

    /// A JSON module (`import data from './x.json' with { type: 'json' }`): a Synthetic
    /// Module Record whose only export, `default`, is the parsed value. It has no code,
    /// so it is linked at once and its evaluation does nothing.
    fn json_module_record(&mut self, url: &Rc<str>, src: &Rc<str>, ty: ModuleType) -> Result<usize, Val> {
        let value = crate::builtins::json_parse(self, Val::Undefined, &[Val::String(Rc::clone(src))], None)?;
        self.synthetic_default_module(url, value, ty)
    }

    /// The bytes of the resource at `url`, for a `type: 'bytes'` import.
    fn fetch_module_bytes(&mut self, url: &Rc<str>, specifier: &str) -> Result<Vec<u8>, Val> {
        if let Some(src) = self.module_sources.get(url) {
            return Ok(src.as_bytes().to_vec());
        }
        let Some(h) = self.module_host.clone() else {
            return Err(self.type_error_v(&format!("Cannot find module '{specifier}' (resolved '{url}')")));
        };
        let started = Instant::now();
        let res = h.fetch_bytes(url);
        if let Some(d) = self.deadline.as_mut() {
            *d += started.elapsed();
        }
        res.map_err(|e| self.type_error_v(&format!("Failed to load module '{url}': {e}")))
    }

    /// A Uint8Array over a new immutable ArrayBuffer holding `bytes`.
    fn immutable_uint8_array(&mut self, bytes: Vec<u8>) -> Result<Val, Val> {
        let kind = crate::heap::TypedArrayKind::Uint8;
        let proto = self.realm.typed_array_protos[kind as usize];
        let (ta, buf) = crate::typed_array::alloc_ta(self, kind, 0, proto)?;
        let len = bytes.len();
        if let ObjectKind::ArrayBuffer { data, immutable, .. } = &mut self.heap.get_mut(buf).kind {
            *data = bytes.into();
            *immutable = true;
        }
        if let ObjectKind::TypedArray { length, .. } = &mut self.heap.get_mut(ta).kind {
            *length = Some(len);
        }
        Ok(Val::Object(ta))
    }

    /// A Synthetic Module Record (JSON, text or bytes) whose only export, `default`, is
    /// `value`. It has no code, so it is linked at once and its evaluation does nothing.
    fn synthetic_default_module(&mut self, url: &Rc<str>, value: Val, ty: ModuleType) -> Result<usize, Val> {
        let empty = crate::parser::parse_module("").map_err(|e| self.syntax_error_v(&e.to_string()))?;
        let (code, _) = crate::compiler::compile_module_record(&empty, url, Rc::from("")).map_err(|e| self.syntax_error_v(&e.to_string()))?;
        let env = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        let getter = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::ReturnValue(value)), 0);
        self.heap.insert_prop(env, Rc::from("default"), Property { slot: Slot::Data(Val::Object(getter)), enumerable: false, writable: false, configurable: false });
        let info = ModuleInfo { local_exports: vec![(Rc::from("default"), Rc::from("default"))], ..ModuleInfo::default() };
        let m = self.modules.records.len();
        self.modules.records.push(ModuleRecord {
            url: Rc::clone(url),
            code,
            info: Rc::new(info),
            status: ModStatus::Linked,
            deps: Vec::new(),
            env: Some(env),
            body_gen: None,
            ns: None,
            ns_filled: false,
            deferred_ns: None,
            error: None,
            dfs_index: 0,
            dfs_ancestor: 0,
            cycle_root: m,
            async_eval: false,
            async_order: 0,
            pending_deps: 0,
            async_parents: Vec::new(),
            top_cap: None,
        });
        self.modules.by_url.insert((self.heap.cur_realm, Rc::clone(url), ty), m);
        Ok(m)
    }

    /// LoadRequestedModules: loads every module reachable from `url` that is not linked
    /// yet. Returns the root's record.
    fn load_module_graph(&mut self, url: Rc<str>, specifier: &str, ty: ModuleType) -> Result<usize, Val> {
        let root = self.module_record_for(&url, specifier, ty)?;
        let mut work = vec![root];
        let mut seen = HashSet::from([root]);
        while let Some(m) = work.pop() {
            if self.rec(m).status != ModStatus::Unlinked {
                // Linked before: its whole graph is loaded.
                continue;
            }
            let info = Rc::clone(&self.rec(m).info);
            if self.rec(m).deps.len() != info.requests.len() {
                let referrer = Rc::clone(&self.rec(m).url);
                let mut deps = Vec::with_capacity(info.requests.len());
                for (i, spec) in info.requests.iter().enumerate() {
                    let child_url = self.resolve_module_url(Some(&referrer), spec);
                    let ty = info.types.get(i).copied().unwrap_or_default();
                    deps.push(self.module_record_for(&child_url, spec, ty)?);
                }
                self.rec_mut(m).deps = deps;
            }
            for i in 0..self.rec(m).deps.len() {
                let d = self.rec(m).deps[i];
                if seen.insert(d) {
                    work.push(d);
                }
            }
        }
        Ok(root)
    }

    // -----------------------------------------------------------------------
    // Export resolution

    /// Guards the Rust recursion of the graph walks like a native re-entry.
    fn module_walk_enter(&mut self) -> Result<(), Val> {
        if self.native_depth >= crate::vm::MAX_NATIVE_DEPTH || self.native_stack_exhausted() {
            return Err(self.range_error_v("Maximum module nesting depth exceeded"));
        }
        self.native_depth += 1;
        Ok(())
    }

    /// ResolveExport (§16.2.1.6.3).
    fn resolve_export(&mut self, m: usize, name: &Rc<str>) -> Result<Resolution, Val> {
        let mut set = Vec::new();
        self.resolve_export_in(m, name, &mut set)
    }

    fn resolve_export_in(&mut self, m: usize, name: &Rc<str>, set: &mut Vec<(usize, Rc<str>)>) -> Result<Resolution, Val> {
        if set.iter().any(|(sm, sn)| *sm == m && sn == name) {
            // A circular import request.
            return Ok(Resolution::NotFound);
        }
        set.push((m, Rc::clone(name)));
        let info = Rc::clone(&self.rec(m).info);
        if let Some((_, local)) = info.local_exports.iter().find(|(e, _)| e == name) {
            return Ok(Resolution::Binding(m, Rc::clone(local)));
        }
        if let Some(e) = info.indirect_exports.iter().find(|e| &e.export == name) {
            let imported = self.rec(m).deps[e.request];
            return match &e.import {
                None => Ok(Resolution::Namespace(imported)),
                Some(import) => {
                    self.module_walk_enter()?;
                    let r = self.resolve_export_in(imported, import, set);
                    self.native_depth -= 1;
                    r
                }
            };
        }
        if &**name == "default" {
            // `export *` never provides a default export.
            return Ok(Resolution::NotFound);
        }
        let mut star: Option<Resolution> = None;
        for &r in &info.star_exports {
            let imported = self.rec(m).deps[r];
            self.module_walk_enter()?;
            let res = self.resolve_export_in(imported, name, set);
            self.native_depth -= 1;
            match res? {
                Resolution::Ambiguous => return Ok(Resolution::Ambiguous),
                Resolution::NotFound => {}
                found => match &star {
                    None => star = Some(found),
                    Some(prev) => {
                        let same = match (prev, &found) {
                            (Resolution::Binding(pm, pn), Resolution::Binding(fm, f_n)) => pm == fm && pn == f_n,
                            (Resolution::Namespace(pm), Resolution::Namespace(fm)) => pm == fm,
                            _ => false,
                        };
                        if !same {
                            return Ok(Resolution::Ambiguous);
                        }
                    }
                },
            }
        }
        Ok(star.unwrap_or(Resolution::NotFound))
    }

    /// GetExportedNames (§16.2.1.6.2).
    fn exported_names(&mut self, m: usize) -> Result<Vec<Rc<str>>, Val> {
        let mut visited = HashSet::new();
        let mut out = Vec::new();
        self.exported_names_in(m, &mut visited, &mut out)?;
        Ok(out)
    }

    fn exported_names_in(&mut self, m: usize, visited: &mut HashSet<usize>, out: &mut Vec<Rc<str>>) -> Result<(), Val> {
        if !visited.insert(m) {
            // A circular `export *`.
            return Ok(());
        }
        let info = Rc::clone(&self.rec(m).info);
        let start = out.len();
        let mut own: Vec<Rc<str>> = Vec::new();
        own.extend(info.local_exports.iter().map(|(e, _)| Rc::clone(e)));
        own.extend(info.indirect_exports.iter().map(|e| Rc::clone(&e.export)));
        let _ = start;
        let mut names: Vec<Rc<str>> = own;
        for &r in &info.star_exports {
            let imported = self.rec(m).deps[r];
            let mut star_names = Vec::new();
            self.module_walk_enter()?;
            let res = self.exported_names_in(imported, visited, &mut star_names);
            self.native_depth -= 1;
            res?;
            for n in star_names {
                if &*n != "default" && !names.contains(&n) {
                    names.push(n);
                }
            }
        }
        out.extend(names);
        Ok(())
    }

    fn unresolvable_error(&mut self, m: usize, request: usize, name: &str, ambiguous: bool) -> Val {
        let spec = Rc::clone(&self.rec(m).info.requests[request]);
        let msg = if ambiguous {
            format!("The requested module '{spec}' contains conflicting star exports for name '{name}'")
        } else {
            format!("The requested module '{spec}' does not provide an export named '{name}'")
        };
        self.syntax_error_v(&msg)
    }

    // -----------------------------------------------------------------------
    // Namespaces

    /// GetModuleNamespace (§16.2.1.10): the namespace object of `m`, created once.
    pub(crate) fn module_namespace(&mut self, m: usize) -> Result<ObjRef, Val> {
        if let Some(ns) = self.rec(m).ns {
            return Ok(ns);
        }
        let ns = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        {
            let o = self.heap.get_mut(ns);
            o.is_module_ns = true;
            o.extensible = false;
        }
        let tag_sym = self.realm.sym_to_string_tag;
        self.heap.get_mut(ns).insert_sym(
            tag_sym,
            Property { slot: Slot::Data(Val::str("Module")), enumerable: false, writable: false, configurable: false },
        );
        self.rec_mut(m).ns = Some(ns);
        if matches!(self.rec(m).status, ModStatus::Unlinked | ModStatus::Linking) {
            // Its bindings (and those of modules it re-exports) do not exist yet.
            self.modules.pending_ns.push(m);
        } else {
            self.fill_namespace(m)?;
        }
        Ok(ns)
    }

    /// ModuleNamespaceCreate: one accessor per unambiguous export name; its getter reads
    /// the live binding (or returns the re-exported namespace).
    fn fill_namespace(&mut self, m: usize) -> Result<(), Val> {
        let Some(ns) = self.rec(m).ns else { return Ok(()) };
        if self.rec(m).ns_filled {
            return Ok(());
        }
        self.rec_mut(m).ns_filled = true;
        self.fill_namespace_object(m, ns, false)
    }

    /// Defines `m`'s exports on the namespace object `ns`. A deferred namespace never
    /// has a "then" export, so it can never be mistaken for a thenable.
    fn fill_namespace_object(&mut self, m: usize, ns: ObjRef, deferred: bool) -> Result<(), Val> {
        let names = self.exported_names(m)?;
        for name in names {
            if deferred && &*name == "then" {
                continue;
            }
            let getter = match self.resolve_export(m, &name)? {
                Resolution::Binding(t, binding) => {
                    let Some(env) = self.rec(t).env else { continue };
                    match self.heap.get_prop(env, &binding) {
                        Some(Property { slot: Slot::Data(Val::Object(g)), .. }) => g,
                        _ => continue,
                    }
                }
                Resolution::Namespace(t) => {
                    let target = self.module_namespace(t)?;
                    self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::ReturnValue(Val::Object(target))), 0)
                }
                Resolution::NotFound | Resolution::Ambiguous => continue,
            };
            self.heap.insert_prop(ns, name, Property { slot: Slot::Accessor { get: Some(getter), set: None }, enumerable: true, writable: true, configurable: false });
        }
        Ok(())
    }

    /// GetModuleNamespace(module, defer): the deferred namespace object of `m`, created
    /// once. It starts without its exports; the first string-keyed access other than
    /// "then" evaluates `m` (EnsureDeferredNamespaceEvaluation) and fills them in.
    pub(crate) fn module_deferred_namespace(&mut self, m: usize) -> ObjRef {
        if let Some(ns) = self.rec(m).deferred_ns {
            return ns;
        }
        let mut obj = Object::new(None, ObjectKind::Ordinary);
        obj.is_module_ns = true;
        obj.deferred_ns = true;
        obj.extensible = false;
        // Dictionary mode keeps property inline caches off it, so no cached lookup can
        // skip the evaluation that a property access triggers.
        obj.shape = crate::heap::DICT_SHAPE;
        obj.dict = Some(Box::default());
        let ns = self.heap.alloc(obj);
        let tag_sym = self.realm.sym_to_string_tag;
        self.heap.get_mut(ns).insert_sym(
            tag_sym,
            Property {
                slot: Slot::Data(Val::str("Deferred Module")),
                enumerable: false,
                writable: false,
                configurable: false,
            },
        );
        self.rec_mut(m).deferred_ns = Some(ns);
        self.modules.deferred_of.insert(ns, m);
        ns
    }

    /// EnsureDeferredNamespaceEvaluation: evaluates the module of the deferred namespace
    /// `ns` synchronously. A module (or a dependency) that is evaluating, waiting on
    /// top-level `await` or uses `await` itself cannot run now: a TypeError, with nothing
    /// evaluated. An evaluation error is thrown again on every access.
    pub(crate) fn ensure_deferred_ns(&mut self, ns: ObjRef) -> Result<(), Val> {
        let Some(&m) = self.modules.deferred_of.get(&ns) else {
            self.heap.get_mut(ns).deferred_ns = false;
            return Ok(());
        };
        let mut seen = HashSet::new();
        if !self.ready_for_sync_execution(m, &mut seen) {
            let url = Rc::clone(&self.rec(m).url);
            return Err(self.type_error_v(&format!("Cannot evaluate deferred module '{url}': it or one of its dependencies is still evaluating or uses top-level await")));
        }
        let p = self.evaluate_module(m)?;
        match self.promise_settlement(p) {
            Some((true, _)) => {
                self.fill_namespace_object(m, ns, true)?;
                self.heap.get_mut(ns).deferred_ns = false;
                self.modules.deferred_of.remove(&ns);
                Ok(())
            }
            Some((false, e)) => Err(e),
            None => {
                let url = Rc::clone(&self.rec(m).url);
                Err(self.type_error_v(&format!(
                    "Cannot evaluate deferred module '{url}' synchronously"
                )))
            }
        }
    }

    /// ReadyForSyncExecution: whether `m` and everything it imports can be evaluated
    /// synchronously right now.
    fn ready_for_sync_execution(&self, m: usize, seen: &mut HashSet<usize>) -> bool {
        if !seen.insert(m) {
            return true;
        }
        let r = self.rec(m);
        match r.status {
            ModStatus::Evaluated => {
                // Done, unless it is part of a cycle still waiting on top-level await.
                let root = self.rec(r.cycle_root);
                return !(root.async_eval
                    && root.error.is_none()
                    && root.status != ModStatus::Evaluated);
            }
            ModStatus::Evaluating | ModStatus::EvaluatingAsync => return false,
            _ => {}
        }
        if r.info.has_tla {
            return false;
        }
        r.deps
            .iter()
            .all(|&d| self.ready_for_sync_execution(d, seen))
    }

    /// GatherAsynchronousTransitiveDependencies: the modules with top-level `await`
    /// (or still waiting on one) that `m` depends on, which a deferred import of `m`
    /// evaluates eagerly. Appends to `out` without duplicates.
    fn gather_async_transitive_deps(
        &self,
        m: usize,
        seen: &mut HashSet<usize>,
        out: &mut Vec<usize>,
    ) {
        if !seen.insert(m) {
            return;
        }
        let r = self.rec(m);
        match r.status {
            ModStatus::Evaluating => return,
            ModStatus::Evaluated | ModStatus::EvaluatingAsync => {
                let root = self.rec(r.cycle_root);
                if root.async_eval
                    && root.error.is_none()
                    && root.status != ModStatus::Evaluated
                    && !out.contains(&m)
                {
                    out.push(m);
                }
                return;
            }
            _ => {}
        }
        if r.info.has_tla {
            if !out.contains(&m) {
                out.push(m);
            }
            return;
        }
        for &d in &r.deps {
            self.gather_async_transitive_deps(d, seen, out);
        }
    }

    fn fill_pending_namespaces(&mut self) -> Result<(), Val> {
        let pending = std::mem::take(&mut self.modules.pending_ns);
        let mut keep = Vec::new();
        for m in pending {
            if matches!(self.rec(m).status, ModStatus::Unlinked | ModStatus::Linking) {
                keep.push(m);
            } else {
                self.fill_namespace(m)?;
            }
        }
        self.modules.pending_ns.extend(keep);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Linking

    /// Link() (§16.2.1.5.1).
    fn link_module(&mut self, m: usize) -> Result<(), Val> {
        let mut stack = Vec::new();
        if let Err(e) = self.inner_link(m, &mut stack, 0) {
            for s in stack {
                let r = self.rec_mut(s);
                r.status = ModStatus::Unlinked;
                r.env = None;
                r.body_gen = None;
            }
            return Err(e);
        }
        self.fill_pending_namespaces()
    }

    /// InnerModuleLinking (§16.2.1.5.1.1).
    fn inner_link(&mut self, m: usize, stack: &mut Vec<usize>, mut index: usize) -> Result<usize, Val> {
        if self.rec(m).status != ModStatus::Unlinked {
            return Ok(index);
        }
        self.module_walk_enter()?;
        let r = (|| {
            {
                let r = self.rec_mut(m);
                r.status = ModStatus::Linking;
                r.dfs_index = index;
                r.dfs_ancestor = index;
            }
            index += 1;
            stack.push(m);
            for i in 0..self.rec(m).deps.len() {
                let d = self.rec(m).deps[i];
                index = self.inner_link(d, stack, index)?;
                if self.rec(d).status == ModStatus::Linking {
                    let anc = self.rec(m).dfs_ancestor.min(self.rec(d).dfs_ancestor);
                    self.rec_mut(m).dfs_ancestor = anc;
                }
            }
            self.initialize_module_environment(m)?;
            if self.rec(m).dfs_ancestor == self.rec(m).dfs_index {
                while let Some(s) = stack.pop() {
                    self.rec_mut(s).status = ModStatus::Linked;
                    if s == m {
                        break;
                    }
                }
            }
            Ok(index)
        })();
        self.native_depth -= 1;
        r
    }

    /// InitializeEnvironment (§16.2.1.6.4): checks the module's imports and indirect
    /// exports, then runs the first phase of its module function.
    fn initialize_module_environment(&mut self, m: usize) -> Result<(), Val> {
        let info = Rc::clone(&self.rec(m).info);
        for e in &info.indirect_exports {
            let Some(import) = &e.import else { continue };
            let imported = self.rec(m).deps[e.request];
            match self.resolve_export(imported, import)? {
                Resolution::NotFound => return Err(self.unresolvable_error(m, e.request, import, false)),
                Resolution::Ambiguous => return Err(self.unresolvable_error(m, e.request, import, true)),
                _ => {}
            }
        }
        let mut args = vec![Val::Undefined; 1 + info.requests.len()];
        for imp in &info.imports {
            let imported = self.rec(m).deps[imp.request];
            if let Some(name) = &imp.name {
                match self.resolve_export(imported, name)? {
                    Resolution::NotFound => return Err(self.unresolvable_error(m, imp.request, name, false)),
                    Resolution::Ambiguous => return Err(self.unresolvable_error(m, imp.request, name, true)),
                    _ => {}
                }
            }
            let ns = if info.deferred[imp.request] {
                self.module_deferred_namespace(imported)
            } else {
                self.module_namespace(imported)?
            };
            args[1 + imp.request] = Val::Object(ns);
        }
        let env = self.heap.alloc(Object::new(None, ObjectKind::Ordinary));
        args[0] = Val::Object(env);
        self.rec_mut(m).env = Some(env);
        let code = Rc::clone(&self.rec(m).code);
        // The module function suspends at once (GenInit) and hands back its generator.
        self.push_frame(code, None, Val::Undefined, args, None, None, None, None, None, true)?;
        let body_gen = match self.run()? {
            Val::Object(g) => g,
            _ => return Err(self.type_error_v("module function did not suspend")),
        };
        self.rec_mut(m).body_gen = Some(body_gen);
        self.resume_generator_v(body_gen, GenResume::Next, Val::Undefined)?;
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Evaluation

    /// Evaluate() (§16.2.1.5.3): the promise of the evaluation of `m`'s graph.
    fn evaluate_module(&mut self, m: usize) -> Result<ObjRef, Val> {
        let mut m = m;
        if matches!(self.rec(m).status, ModStatus::EvaluatingAsync | ModStatus::Evaluated) {
            m = self.rec(m).cycle_root;
        }
        if let Some(p) = self.rec(m).top_cap {
            return Ok(p);
        }
        let p = self.new_promise(None);
        // The importer (or the embedder) reports a failed evaluation itself.
        if let ObjectKind::Promise(pd) = &mut self.heap.get_mut(p).kind {
            pd.handled = true;
        }
        self.rec_mut(m).top_cap = Some(p);
        let mut stack = Vec::new();
        match self.inner_evaluate(m, &mut stack, 0) {
            Err(e) => {
                for s in stack {
                    let r = self.rec_mut(s);
                    r.status = ModStatus::Evaluated;
                    r.error = Some(e.clone());
                    r.body_gen = None;
                }
                if self.terminating {
                    return Err(e);
                }
                self.reject_promise_v(p, e);
            }
            Ok(_) => {
                if !self.rec(m).async_eval {
                    self.resolve_promise_v(p, Val::Undefined)?;
                }
            }
        }
        Ok(p)
    }

    /// InnerModuleEvaluation (§16.2.1.5.3.1).
    fn inner_evaluate(&mut self, m: usize, stack: &mut Vec<usize>, mut index: usize) -> Result<usize, Val> {
        match self.rec(m).status {
            ModStatus::EvaluatingAsync | ModStatus::Evaluated => {
                return match self.rec(m).error.clone() {
                    None => Ok(index),
                    Some(e) => Err(e),
                };
            }
            ModStatus::Evaluating => return Ok(index),
            _ => {}
        }
        self.module_walk_enter()?;
        let r = (|| {
            {
                let r = self.rec_mut(m);
                r.status = ModStatus::Evaluating;
                r.dfs_index = index;
                r.dfs_ancestor = index;
                r.pending_deps = 0;
            }
            index += 1;
            stack.push(m);
            // The evaluation list: each eager request in order, and for a deferred one
            // only its asynchronous transitive dependencies.
            let info = Rc::clone(&self.rec(m).info);
            let mut list: Vec<usize> = Vec::with_capacity(info.requests.len());
            for (i, &deferred) in info.deferred.iter().enumerate().take(info.requests.len()) {
                let d = self.rec(m).deps[i];
                if deferred {
                    let mut seen = HashSet::new();
                    let mut extra = Vec::new();
                    self.gather_async_transitive_deps(d, &mut seen, &mut extra);
                    for x in extra {
                        if !list.contains(&x) {
                            list.push(x);
                        }
                    }
                } else if !list.contains(&d) {
                    list.push(d);
                }
            }
            for mut d in list {
                index = self.inner_evaluate(d, stack, index)?;
                if self.rec(d).status == ModStatus::Evaluating {
                    let anc = self.rec(m).dfs_ancestor.min(self.rec(d).dfs_ancestor);
                    self.rec_mut(m).dfs_ancestor = anc;
                } else {
                    d = self.rec(d).cycle_root;
                    if let Some(e) = self.rec(d).error.clone() {
                        return Err(e);
                    }
                }
                if self.rec(d).async_eval {
                    self.rec_mut(m).pending_deps += 1;
                    self.rec_mut(d).async_parents.push(m);
                }
            }
            if self.rec(m).pending_deps > 0 || self.rec(m).info.has_tla {
                let order = self.modules.async_counter;
                self.modules.async_counter += 1;
                let r = self.rec_mut(m);
                r.async_eval = true;
                r.async_order = order;
                if r.pending_deps == 0 {
                    self.execute_async_module(m);
                }
            } else {
                self.execute_module(m, None)?;
            }
            if self.rec(m).dfs_ancestor == self.rec(m).dfs_index {
                while let Some(s) = stack.pop() {
                    let r = self.rec_mut(s);
                    r.status = if r.async_eval { ModStatus::EvaluatingAsync } else { ModStatus::Evaluated };
                    r.cycle_root = m;
                    if s == m {
                        break;
                    }
                }
            }
            Ok(index)
        })();
        self.native_depth -= 1;
        r
    }

    /// ExecuteModule: runs the body (the module function's second phase). With
    /// `capability`, the body is an async module body that settles that promise.
    fn execute_module(&mut self, m: usize, capability: Option<ObjRef>) -> Result<(), Val> {
        let Some(body_gen) = self.rec(m).body_gen else { return Ok(()) };
        if let Some(p) = capability
            && let ObjectKind::Generator(gd) = &mut self.heap.get_mut(body_gen).kind
        {
            gd.async_promise = Some(p);
        }
        let r = self.resume_generator_v(body_gen, GenResume::Next, Val::Undefined);
        if capability.is_none() {
            self.rec_mut(m).body_gen = None;
        }
        r.map(|_| ())
    }

    /// ExecuteAsyncModule (§16.2.1.5.3.2).
    fn execute_async_module(&mut self, m: usize) {
        let p = self.new_promise(None);
        let on_ok = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::ModuleAsync { module: m, rejected: false }), 1);
        let on_err = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::ModuleAsync { module: m, rejected: true }), 1);
        self.attach_promise_reaction(
            p,
            PromiseReaction { on_fulfilled: Some(Val::Object(on_ok)), on_rejected: Some(Val::Object(on_err)), next: None, async_resume: None },
        );
        if let Err(e) = self.execute_module(m, Some(p)) {
            // The body could not start (the native stack is exhausted).
            self.reject_promise_v(p, e);
        }
    }

    /// GatherAvailableAncestors (§16.2.1.5.3.3).
    fn gather_available_ancestors(&mut self, m: usize, exec: &mut Vec<usize>) {
        let parents = self.rec(m).async_parents.clone();
        for p in parents {
            let root = self.rec(p).cycle_root;
            if exec.contains(&p) || self.rec(root).error.is_some() {
                continue;
            }
            let left = self.rec(p).pending_deps.saturating_sub(1);
            self.rec_mut(p).pending_deps = left;
            if left == 0 {
                exec.push(p);
                if !self.rec(p).info.has_tla {
                    self.gather_available_ancestors(p, exec);
                }
            }
        }
    }

    /// AsyncModuleExecutionFulfilled (§16.2.1.5.3.4).
    pub(crate) fn async_module_fulfilled(&mut self, m: usize) {
        if self.rec(m).status == ModStatus::Evaluated {
            return;
        }
        {
            let r = self.rec_mut(m);
            r.async_eval = false;
            r.status = ModStatus::Evaluated;
            r.body_gen = None;
        }
        if let Some(p) = self.rec(m).top_cap {
            let _ = self.resolve_promise_v(p, Val::Undefined);
        }
        let mut exec = Vec::new();
        self.gather_available_ancestors(m, &mut exec);
        exec.sort_by_key(|&x| self.rec(x).async_order);
        for x in exec {
            if self.rec(x).status == ModStatus::Evaluated {
                continue;
            }
            if self.rec(x).info.has_tla {
                self.execute_async_module(x);
                continue;
            }
            match self.execute_module(x, None) {
                Err(e) => self.async_module_rejected(x, e),
                Ok(()) => {
                    {
                        let r = self.rec_mut(x);
                        r.async_eval = false;
                        r.status = ModStatus::Evaluated;
                    }
                    if let Some(p) = self.rec(x).top_cap {
                        let _ = self.resolve_promise_v(p, Val::Undefined);
                    }
                }
            }
        }
    }

    /// AsyncModuleExecutionRejected (§16.2.1.5.3.5).
    pub(crate) fn async_module_rejected(&mut self, m: usize, error: Val) {
        if self.rec(m).status == ModStatus::Evaluated {
            return;
        }
        {
            let r = self.rec_mut(m);
            r.error = Some(error.clone());
            r.status = ModStatus::Evaluated;
            r.body_gen = None;
        }
        // This module's own importers hear first, then the modules waiting on it (the
        // order of ecma262 PR #3353, which test262's rejection-order checks).
        if let Some(p) = self.rec(m).top_cap {
            self.reject_promise_v(p, error.clone());
        }
        let parents = self.rec(m).async_parents.clone();
        for p in parents {
            self.async_module_rejected(p, error.clone());
        }
    }

    // -----------------------------------------------------------------------
    // Entry points

    /// Loads, links and evaluates the module at `url`: its record and the promise of
    /// its evaluation (already settled unless the graph uses top-level `await`).
    pub(crate) fn import_resolved_module(&mut self, url: Rc<str>, specifier: &str, ty: ModuleType) -> Result<(usize, ObjRef), Val> {
        let m = self.load_module_graph(url, specifier, ty)?;
        self.link_module(m)?;
        let p = self.evaluate_module(m)?;
        Ok((m, p))
    }

    /// `import()` (§13.3.10.1, ContinueDynamicImport): a promise for the namespace of
    /// `specifier` once its graph has evaluated.
    /// Only a termination (time budget, `terminate()`) is returned as an error.
    pub(crate) fn dynamic_import(
        &mut self,
        referrer: Option<&str>,
        specifier: &str,
        promise: ObjRef,
        defer: bool,
        ty: ModuleType,
    ) -> Result<(), Val> {
        let url = self.resolve_module_url(referrer, specifier);
        let res = if defer {
            self.import_deferred_module(url, specifier, ty)
        } else {
            self.import_resolved_module(url, specifier, ty)
                .and_then(|(m, ev)| Ok((self.module_namespace(m)?, ev)))
        };
        match res {
            Ok((ns, ev)) => {
                let on_ok = self.alloc_builtin_fn(ObjectKind::PromiseHelper(PromiseHelperKind::ReturnValue(Val::Object(ns))), 1);
                self.attach_promise_reaction(
                    ev,
                    PromiseReaction { on_fulfilled: Some(Val::Object(on_ok)), on_rejected: None, next: Some(Capability::Native(promise)), async_resume: None },
                );
            }
            Err(e) if self.terminating => return Err(e),
            Err(e) => self.reject_promise_v(promise, e),
        }
        Ok(())
    }

    /// `import.defer()`: loads and links the graph, evaluates only the modules with
    /// top-level `await` that it depends on, and returns the deferred namespace with the
    /// promise of those evaluations.
    fn import_deferred_module(
        &mut self,
        url: Rc<str>,
        specifier: &str,
        ty: ModuleType,
    ) -> Result<(ObjRef, ObjRef), Val> {
        let m = self.load_module_graph(url, specifier, ty)?;
        self.link_module(m)?;
        let ns = self.module_deferred_namespace(m);
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        self.gather_async_transitive_deps(m, &mut seen, &mut list);
        // Wait for each in turn: the chain settles once all have fulfilled, or with the
        // first rejection.
        let mut chain: Option<ObjRef> = None;
        for x in list {
            let p = self.evaluate_module(x)?;
            chain = Some(match chain {
                None => p,
                Some(prev) => {
                    let next = self.new_promise(None);
                    let then = self.alloc_builtin_fn(
                        ObjectKind::PromiseHelper(PromiseHelperKind::ReturnValue(Val::Object(p))),
                        1,
                    );
                    self.attach_promise_reaction(
                        prev,
                        PromiseReaction {
                            on_fulfilled: Some(Val::Object(then)),
                            on_rejected: None,
                            next: Some(Capability::Native(next)),
                            async_resume: None,
                        },
                    );
                    next
                }
            });
        }
        let done = match chain {
            Some(p) => p,
            None => {
                let p = self.new_promise(None);
                self.resolve_promise_v(p, Val::Undefined)?;
                p
            }
        };
        Ok((ns, done))
    }

    /// Imports `specifier` and returns its namespace when its evaluation has finished
    /// synchronously (no top-level `await` pending), or its evaluation error.
    pub(crate) fn load_module_v(&mut self, referrer: Option<&str>, specifier: &str) -> Result<ObjRef, Val> {
        let url = self.resolve_module_url(referrer, specifier);
        let (m, ev) = self.import_resolved_module(url, specifier, ModuleType::JavaScript)?;
        match self.promise_settlement(ev) {
            Some((true, _)) => self.module_namespace(m),
            Some((false, e)) => Err(e),
            None => Err(self.type_error_v(&format!("Module '{specifier}' is still evaluating (top-level await)"))),
        }
    }

    /// `Some((fulfilled, value))` once `p` is settled.
    pub(crate) fn promise_settlement(&self, p: ObjRef) -> Option<(bool, Val)> {
        match &self.heap.get(p).kind {
            ObjectKind::Promise(pd) => match pd.state {
                PromiseState::Pending => None,
                PromiseState::Fulfilled => Some((true, pd.value.clone())),
                PromiseState::Rejected => Some((false, pd.value.clone())),
            },
            _ => None,
        }
    }
}
