//! Style cascade, indexed selector lookup, inheritance resolution, and computed style tree generation.

use crate::matcher::matches_selector;
use crate::properties::{apply_css_wide_keyword, inherit_from_parent};
use crate::user_agent::user_agent_stylesheet;
use crate::values::{
    BORDER_MEDIUM_PX, BorderStyle, BoxShadowLayer,
    AlignSelf, BackgroundPosition, CalcLength, CalcOp, ClearMode,
    ComputedValues, ContainerKind, ContentVisibility, ContentKind, Direction, Display, FloatMode, GridTrack, Length, MixBlendMode,
    ObjectFit, OverflowWrap, PosCoord, Position, TextAlign, TextOverflow, TextTransform,
    QueryContainerLink, Transform2d, VerticalAlign, WhiteSpace, WordBreak,
};
use nirvana_core::arena::Id;
use nirvana_core::color::Rgba;
use nirvana_css::ast::{
    AttrOp, Combinator, Declaration, GridTrackDef, PropertyValue, Selector, SimpleSelector, Specificity,
    StyleSheet,
};
use nirvana_dom::node::{Node, NodeData};
use nirvana_css::container_query::{ContainerQueryList, ContainerType as QueryContainerType, QueryContainerContext};
use nirvana_dom::{DomTree, NodeType};
use rayon::prelude::*;
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::Arc;

const ROOT_FONT_SIZE_PX: f32 = 16.0;
const ASSUMED_VW_PX: f32 = 3.92;
const ASSUMED_VH_PX: f32 = 8.0;

/// `font-family`, `font-weight` and italic of the element being styled.
type ActiveFont = (Option<Arc<[String]>>, u16, bool);

thread_local! {
    static ACTIVE_VW_PX: Cell<f32> = const { Cell::new(ASSUMED_VW_PX) };
    static ACTIVE_VH_PX: Cell<f32> = const { Cell::new(ASSUMED_VH_PX) };
    /// Computed font-size of the root element: what `rem` resolves against.
    static ACTIVE_REM_PX: Cell<f32> = const { Cell::new(ROOT_FONT_SIZE_PX) };
    /// Computed line height of the element being styled: what `lh` resolves against.
    static ACTIVE_LH_PX: Cell<f32> = const { Cell::new(ROOT_FONT_SIZE_PX * 1.2) };
    /// Font choice of the element being styled: what `ch`, `ex`, `cap` and `ic` measure.
    static ACTIVE_FONT: std::cell::RefCell<ActiveFont> =
        const { std::cell::RefCell::new((None, 400, false)) };
}

/// Measured content-box sizes of query containers, from the last layout.
pub type ContainerSizes = HashMap<Id<Node>, (f32, f32)>;

thread_local! {
    static ACTIVE_CONTAINER_SIZES: std::cell::RefCell<Option<Arc<ContainerSizes>>> =
        const { std::cell::RefCell::new(None) };
}

/// Per-thread query container sizes for one style pass.
struct ContainerSizeGuard(Option<Arc<ContainerSizes>>);

impl ContainerSizeGuard {
    fn enter(sizes: Option<Arc<ContainerSizes>>) -> Self {
        Self(ACTIVE_CONTAINER_SIZES.with(|c| c.replace(sizes)))
    }
}

impl Drop for ContainerSizeGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_CONTAINER_SIZES.with(|c| *c.borrow_mut() = prev);
    }
}

/// The nearest ancestor element of `node_id` (its parent in the DOM, skipping non-elements).
fn parent_element(dom: &DomTree, node_id: Id<Node>) -> Option<Id<Node>> {
    let mut cur = dom.parent(node_id);
    while let Some(id) = cur {
        if dom.node_type(id) == Some(NodeType::Element) {
            return Some(id);
        }
        cur = dom.parent(id);
    }
    None
}

/// The query containers seen by a child of `parent_node`: the parent itself when it is a
/// container, then the parent's own chain.
fn child_container_chain(parent_node: Id<Node>, parent: &ComputedValues) -> Option<Arc<QueryContainerLink>> {
    if parent.container_type != ContainerKind::Normal || !parent.container_names.is_empty() {
        Some(Arc::new(QueryContainerLink {
            node: parent_node,
            kind: parent.container_type,
            names: parent.container_names.clone(),
            font_size: parent.font_size,
            parent: parent.query_containers.clone(),
        }))
    } else {
        parent.query_containers.clone()
    }
}

thread_local! {
    /// What the `cq*` units of the element being styled refer to:
    /// `[width, height, inline size, block size]` of its query containers. `None` means
    /// no container, so the units fall back to the viewport.
    static ACTIVE_CQ_BASIS: Cell<Option<[f32; 4]>> = const { Cell::new(None) };
}

/// Measured content-box size of a query container (viewport-sized before first layout).
fn measured_container_size(node: Id<Node>) -> (f32, f32) {
    let vw = ACTIVE_VW_PX.with(|c| c.get()) * 100.0;
    let vh = ACTIVE_VH_PX.with(|c| c.get()) * 100.0;
    ACTIVE_CONTAINER_SIZES.with(|sizes| {
        sizes.borrow().as_ref().and_then(|m| m.get(&node).copied()).unwrap_or((vw, vh))
    })
}

/// The container query unit basis for an element whose query containers are `chain`
/// (CSS Conditional 5 §10): width and inline size come from the nearest container that
/// can be queried on the inline axis, height and block size from the nearest `size`
/// container. An axis with no such container uses the viewport ("small viewport size").
fn container_unit_basis(chain: Option<&Arc<QueryContainerLink>>) -> Option<[f32; 4]> {
    chain?;
    let vw = ACTIVE_VW_PX.with(|c| c.get()) * 100.0;
    let vh = ACTIVE_VH_PX.with(|c| c.get()) * 100.0;
    let (mut inline, mut block) = (None, None);
    let mut cur = chain;
    while let Some(link) = cur {
        if inline.is_none() && matches!(link.kind, ContainerKind::InlineSize | ContainerKind::Size) {
            inline = Some(measured_container_size(link.node).0);
        }
        if block.is_none() && link.kind == ContainerKind::Size {
            block = Some(measured_container_size(link.node).1);
        }
        if inline.is_some() && block.is_some() {
            break;
        }
        cur = link.parent.as_ref();
    }
    let (w, h) = (inline.unwrap_or(vw), block.unwrap_or(vh));
    Some([w, h, w, h])
}

/// Sets the `cq*` unit basis for one element (or pseudo-element) while it is styled.
struct ContainerUnitGuard(Option<[f32; 4]>);

impl ContainerUnitGuard {
    fn enter(chain: Option<&Arc<QueryContainerLink>>) -> Self {
        Self(ACTIVE_CQ_BASIS.with(|c| c.replace(container_unit_basis(chain))))
    }
}

impl Drop for ContainerUnitGuard {
    fn drop(&mut self) {
        ACTIVE_CQ_BASIS.with(|c| c.set(self.0));
    }
}

/// `[width, height, inline size, block size]` the `cq*` units of the current element use.
fn active_container_basis() -> [f32; 4] {
    ACTIVE_CQ_BASIS.with(Cell::get).unwrap_or_else(|| {
        let w = ACTIVE_VW_PX.with(Cell::get) * 100.0;
        let h = ACTIVE_VH_PX.with(Cell::get) * 100.0;
        [w, h, w, h]
    })
}

/// Whether every `@container` condition of a rule holds for an element whose query
/// containers are `chain` (nearest first). A container that has not been laid out yet is
/// taken to be viewport-sized; the engine styles again once layout has measured it.
fn container_queries_match(queries: &[ContainerQueryList], chain: Option<&Arc<QueryContainerLink>>) -> bool {
    let vw = ACTIVE_VW_PX.with(|c| c.get()) * 100.0;
    let vh = ACTIVE_VH_PX.with(|c| c.get()) * 100.0;
    let mut contexts = Vec::new();
    ACTIVE_CONTAINER_SIZES.with(|sizes| {
        let sizes = sizes.borrow();
        let mut cur = chain;
        while let Some(link) = cur {
            let (w, h) = sizes.as_ref().and_then(|m| m.get(&link.node).copied()).unwrap_or((vw, vh));
            contexts.push(QueryContainerContext {
                names: link.names.to_vec(),
                container_type: match link.kind {
                    ContainerKind::Normal => QueryContainerType::Normal,
                    ContainerKind::InlineSize => QueryContainerType::InlineSize,
                    ContainerKind::Size => QueryContainerType::Size,
                },
                width: w,
                height: h,
                inline_size: w,
                block_size: h,
                font_size: link.font_size,
                custom_props: HashMap::new(),
            });
            cur = link.parent.as_ref();
        }
    });
    queries.iter().all(|q| q.evaluate_against_ancestors(&contexts))
}

/// Per-thread unit context for one style pass (viewport units and `rem`).
struct ViewportUnitGuard {
    prev_vw: f32,
    prev_vh: f32,
    prev_rem: f32,
}

impl ViewportUnitGuard {
    fn enter(viewport_w: f32, viewport_h: f32, rem_px: f32) -> Self {
        let prev_vw = ACTIVE_VW_PX.with(|c| c.replace((viewport_w / 100.0).max(0.01)));
        let prev_vh = ACTIVE_VH_PX.with(|c| c.replace((viewport_h / 100.0).max(0.01)));
        let prev_rem = ACTIVE_REM_PX.with(|c| c.replace(rem_px));
        Self { prev_vw, prev_vh, prev_rem }
    }
}

impl Drop for ViewportUnitGuard {
    fn drop(&mut self) {
        ACTIVE_VW_PX.with(|c| c.set(self.prev_vw));
        ACTIVE_VH_PX.with(|c| c.set(self.prev_vh));
        ACTIVE_REM_PX.with(|c| c.set(self.prev_rem));
    }
}

fn rem_px() -> f32 {
    ACTIVE_REM_PX.with(Cell::get)
}

/// Maps DOM elements to their fully computed CSS styles.
#[derive(Debug, Clone, Default)]
pub struct StyleTree {
    styles: nirvana_core::IdMap<Id<Node>, Arc<ComputedValues>>,
    pseudo: nirvana_core::IdMap<(Id<Node>, PseudoKind), ComputedValues>,
    /// The page's `@counter-style` rules over the predefined styles; `None` when the page
    /// has none.
    counter_styles: Option<Arc<crate::counter_style::CounterStyleRegistry>>,
}

/// Which pseudo element a style entry belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PseudoKind {
    /// `::before`
    Before,
    /// `::after`
    After,
    /// `::placeholder`
    Placeholder,
    /// `::marker` of a list item.
    Marker,
}

impl PseudoKind {
    /// The selector keyword for this pseudo element.
    pub fn selector_key(self) -> &'static str {
        match self {
            PseudoKind::Before => ":before",
            PseudoKind::After => ":after",
            PseudoKind::Placeholder => ":placeholder",
            PseudoKind::Marker => ":marker",
        }
    }
}

impl StyleTree {
    /// Returns the computed style for a given DOM node.
    pub fn get_style(&self, id: Id<Node>) -> Option<&ComputedValues> {
        self.styles.get(&id).map(|arc| arc.as_ref())
    }

    /// Returns the generated-content style for a node and pseudo element.
    pub fn pseudo_style(&self, id: Id<Node>, kind: PseudoKind) -> Option<&ComputedValues> {
        self.pseudo.get(&(id, kind))
    }

    /// Inserts or replaces the computed style for a node.
    pub fn insert(&mut self, id: Id<Node>, values: ComputedValues) {
        self.styles.insert(id, Arc::new(values));
    }

    /// Inserts or replaces a pseudo-element's style.
    pub fn insert_pseudo(&mut self, id: Id<Node>, kind: PseudoKind, values: ComputedValues) {
        self.pseudo.insert((id, kind), values);
    }

    /// The counter styles the page can use (predefined plus its `@counter-style` rules).
    pub fn counter_styles(&self) -> Arc<crate::counter_style::CounterStyleRegistry> {
        self.counter_styles.clone().unwrap_or_else(crate::counter_style::default_registry)
    }

    /// Sets the counter styles from the page's style sheets.
    pub fn set_counter_styles_from(&mut self, sheets: &[&StyleSheet]) {
        self.counter_styles = if sheets.iter().any(|s| !s.counter_styles.is_empty()) {
            Some(Arc::new(crate::counter_style::CounterStyleRegistry::from_sheets(sheets)))
        } else {
            None
        };
    }

    /// Collects every distinct unresolved background and mask image URL in the tree.
    pub fn background_image_urls(&self) -> Vec<String> {
        let mut urls: Vec<String> = self
            .styles
            .values()
            .flat_map(|s| {
                s.background_image_url
                    .clone()
                    .into_iter()
                    .chain(s.mask_image_url.clone())
                    .chain(layer_urls(s))
                    .chain(s.list_style_image.as_deref().filter(|u| !u.is_empty()).map(str::to_string))
            })
            .collect();
        urls.extend(self.pseudo.values().flat_map(|s| {
            s.background_image_url
                .clone()
                .into_iter()
                .chain(s.mask_image_url.clone())
                .chain(layer_urls(s))
        }));
        urls.sort();
        urls.dedup();
        urls
    }
}

/// Matches one indexed rule against an element. `Some(proximity)` when it applies: the
/// hops to the nearest `@scope` root it matches under, or `u32::MAX` for an unscoped rule.
fn match_entry(dom: &DomTree, node: Id<Node>, entry: &IndexedSelector<'_>, ignore_pseudo: bool) -> Option<u32> {
    let run = |root: Option<Id<Node>>| {
        crate::matcher::with_scope_root(root, || {
            if ignore_pseudo {
                crate::matcher::matches_selector_ignoring_pseudo_elements(node, entry.selector, dom)
            } else {
                matches_selector(node, entry.selector, dom)
            }
        })
    };
    let Some(scopes) = entry.scope else {
        return run(None).then_some(u32::MAX);
    };
    // A scoped selector without `:scope` or `&` is relative to the root, as if it began
    // with `:scope ` (CSS Cascade 6 §2.5.1), so it never matches the root itself.
    let relative = !selector_mentions_scope(entry.selector);
    for (root, hops) in scope_roots(dom, node, scopes, entry.implicit_root) {
        if relative && root == node {
            continue;
        }
        if run(Some(root)) {
            return Some(hops);
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rollback {
    /// `revert`: back to the user-agent origin.
    Origin,
    /// `revert-layer`: back past the declaration's own cascade layer.
    Layer,
    /// `revert-rule`: back to the previous declaration in cascade order.
    Rule,
}

fn rollback_keyword(d: &Declaration) -> Option<Rollback> {
    let PropertyValue::Keyword(k) = &d.value else { return None };
    match k.trim().to_ascii_lowercase().as_str() {
        "revert" => Some(Rollback::Origin),
        "revert-layer" => Some(Rollback::Layer),
        "revert-rule" => Some(Rollback::Rule),
        _ => None,
    }
}

/// Resolves `revert`, `revert-layer` and `revert-rule` (CSS Cascade 5 §7.3, §7.4): when a
/// property's winning declaration is one of them, it and the declarations it rolls back
/// past drop out, and the next one down wins, repeating while that one rolls back too.
/// With nothing left the property takes its inherited or initial value. `keys` gives
/// each declaration's (user-agent origin?, layer rank).
fn resolve_rollbacks<'d>(ordered: &[&'d Declaration], keys: &[(bool, u32)]) -> Vec<&'d Declaration> {
    let mut dropped = vec![false; ordered.len()];
    let mut by_prop: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, d) in ordered.iter().enumerate() {
        by_prop.entry(d.name.to_ascii_lowercase()).or_default().push(i);
    }
    for idxs in by_prop.values() {
        if !idxs.iter().any(|&i| rollback_keyword(ordered[i]).is_some()) {
            continue;
        }
        while let Some(&top) = idxs.iter().rev().find(|&&i| !dropped[i]) {
            let Some(kind) = rollback_keyword(ordered[top]) else { break };
            dropped[top] = true;
            let key = keys.get(top).copied().unwrap_or((false, u32::MAX));
            for &i in idxs.iter().filter(|&&i| i < top) {
                let k = keys.get(i).copied().unwrap_or((false, u32::MAX));
                let past = match kind {
                    Rollback::Origin => !key.0 && !k.0,
                    Rollback::Layer => k == key,
                    Rollback::Rule => false,
                };
                if past {
                    dropped[i] = true;
                }
            }
        }
    }
    ordered.iter().zip(dropped).filter(|(_, d)| !d).map(|(d, _)| *d).collect()
}

/// Cascade ranks for layer names (CSS Cascade 5 §6.4.2): layers in first-seen order,
/// each sub-layer ranked before its parent, because a layer's own rules come after
/// (and beat) the layers nested in it. `@property` defaults rank 0, lowest of all.
fn layer_ranks_post_order<'a>(seen: &[&'a str]) -> HashMap<&'a str, u32> {
    // Children of each layer (by full name; "" is the top) in first-seen order. A
    // sub-layer seen before its parent (`@layer A.B;`) adds the parent then.
    let mut children: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
    let mut known: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
    for &name in seen {
        if name == "__property_defaults" {
            continue;
        }
        let mut parent = "";
        for (i, _) in name.match_indices('.').chain(std::iter::once((name.len(), ""))) {
            let path = &name[..i];
            if known.insert(path) {
                children.entry(parent).or_default().push(path);
            }
            parent = path;
        }
    }
    let mut ranks: HashMap<&'a str, u32> = HashMap::new();
    ranks.insert("__property_defaults", 0);
    let mut next = 1u32;
    // Post-order walk without recursion: (layer, children visited).
    let mut stack: Vec<(&'a str, bool)> = children.get("").map(|c| c.iter().rev().map(|&n| (n, false)).collect()).unwrap_or_default();
    while let Some((name, expanded)) = stack.pop() {
        if expanded {
            ranks.insert(name, next);
            next = next.saturating_add(1);
            continue;
        }
        stack.push((name, true));
        if let Some(kids) = children.get(name) {
            stack.extend(kids.iter().rev().map(|&n| (n, false)));
        }
    }
    ranks
}

/// Whether a selector names the scope root (`:scope` or `&`) anywhere in its compounds.
fn selector_mentions_scope(sel: &Selector) -> bool {
    fn names(s: &SimpleSelector) -> bool {
        match s {
            SimpleSelector::Nesting => true,
            SimpleSelector::PseudoClass(p) => p.eq_ignore_ascii_case("scope"),
            SimpleSelector::Is(list) | SimpleSelector::Where(list) => list.iter().any(selector_mentions_scope),
            _ => false,
        }
    }
    sel.simple_selectors.iter().any(names) || sel.ancestors.iter().any(|seg| seg.simple_selectors.iter().any(names))
}

/// The scope roots `node` is inside for a stack of `@scope` bounds (CSS Cascade 6 §2.5),
/// nearest first, each with its distance in hops. A root is an inclusive ancestor that
/// matches the scope's start selector (the document element for an implicit scope), and
/// `node` is out of that scope when it is, or is inside, a limit element below the root.
pub(crate) fn scope_roots(
    dom: &DomTree,
    node: Id<Node>,
    scopes: &[nirvana_css::ast::ScopeBounds],
    implicit_root: Option<Id<Node>>,
) -> Vec<(Id<Node>, u32)> {
    // Inclusive ancestors of `node`, nearest first.
    let mut chain = Vec::new();
    let mut cur = Some(node);
    while let Some(n) = cur {
        if dom.node_type(n) == Some(NodeType::Element) {
            chain.push(n);
        }
        cur = parent_element(dom, n);
        if chain.len() > 4096 {
            break;
        }
    }
    let matches_any = |n: Id<Node>, sels: &[Selector], root: Option<Id<Node>>| {
        crate::matcher::with_scope_root(root, || sels.iter().any(|s| matches_selector(n, s, dom)))
    };
    // Whether the element at `chain[i]` is in the scope rooted at `chain[r]` (r >= i).
    let in_scope = |i: usize, r: usize, limit: Option<&Vec<Selector>>| {
        let Some(limit) = limit else { return true };
        // A limit element below the root, at or above the element, cuts it off; the root
        // itself only when the limit names it with `:scope` (`to (:scope)` is empty).
        let cut = |k: usize| {
            crate::matcher::with_scope_root(Some(chain[r]), || {
                limit.iter().any(|s| (k < r || selector_mentions_scope(s)) && matches_selector(chain[k], s, dom))
            })
        };
        !(i..=r).any(cut)
    };
    // Positions in `chain` of the valid roots for the scopes seen so far.
    let mut roots: Vec<usize> = Vec::new();
    for (level, bounds) in scopes.iter().enumerate() {
        let mut next = Vec::new();
        for r in 0..chain.len() {
            let is_root = match &bounds.root {
                Some(sels) => {
                    // The start selector's own `:scope` is the outer scope's root.
                    let outer = roots.iter().copied().find(|&o| o >= r).map(|o| chain[o]);
                    matches_any(chain[r], sels, outer)
                }
                None => match implicit_root {
                    Some(owner) => chain[r] == owner,
                    None => r + 1 == chain.len(),
                },
            };
            if !is_root || !in_scope(0, r, bounds.limit.as_ref()) {
                continue;
            }
            // A nested scope's root must itself lie inside the outer scope.
            if level > 0 && !roots.iter().any(|&o| o >= r && in_scope(r, o, scopes[level - 1].limit.as_ref())) {
                continue;
            }
            next.push(r);
        }
        roots = next;
        if roots.is_empty() {
            break;
        }
    }
    roots.into_iter().map(|r| (chain[r], r as u32)).collect()
}

struct MatchedDecl<'a> {
    important: bool,
    origin: u8,
    layer_rank: u32,
    specificity: Specificity,
    /// Hops from the element up to its `@scope` root; `u32::MAX` for an unscoped rule.
    proximity: u32,
    source_order: usize,
    decl: &'a Declaration,
}

#[inline]
fn compare_matched_decl(a: &MatchedDecl<'_>, b: &MatchedDecl<'_>) -> std::cmp::Ordering {
    a.important
        .cmp(&b.important)
        .then_with(|| a.origin.cmp(&b.origin))
        .then_with(|| {
            // CSS Cascade Level 5:
            // Normal rules: earlier layer < later layer < unlayered (u32::MAX)
            // !important rules: unlayered (0) < later layer < earlier layer (u32::MAX)
            let la = if a.important {
                u32::MAX - a.layer_rank
            } else {
                a.layer_rank
            };
            let lb = if b.important {
                u32::MAX - b.layer_rank
            } else {
                b.layer_rank
            };
            la.cmp(&lb)
        })
        .then_with(|| a.specificity.cmp(&b.specificity))
        // CSS Cascade 6 §6.6: at equal specificity the nearer scope root wins.
        .then_with(|| b.proximity.cmp(&a.proximity))
        .then_with(|| a.source_order.cmp(&b.source_order))
}

#[derive(Clone, Copy)]
struct IndexedSelector<'a> {
    origin: u8,
    layer_rank: u32,
    source_order: usize,
    specificity: Specificity,
    ancestor_bloom: Bloom,
    selector: &'a Selector,
    declarations: &'a [Declaration],
    /// The rule's `@container` conditions; all must match.
    container: Option<&'a [ContainerQueryList]>,
    /// The rule's `@scope` bounds, outermost first.
    scope: Option<&'a [nirvana_css::ast::ScopeBounds]>,
    /// The sheet's implicit `@scope` root (its `<style>` element's parent).
    implicit_root: Option<Id<Node>>,
}

/// Ancestor bloom filter: 256 bits, two bits per item.
///
/// It records the tag, id, classes, attribute names and short `name=value` pairs of every
/// ancestor of an element. A rule whose descendant/child compounds need bits that are not
/// set cannot match, so it is skipped before any real selector matching. 256 bits keep the
/// filter useful on deep real-world pages, where a 64-bit filter fills up and passes all.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct Bloom([u64; 4]);

impl Bloom {
    pub(crate) const EMPTY: Bloom = Bloom([0; 4]);

    #[inline]
    fn from_hash(h: u64) -> Bloom {
        let mut b = Bloom::EMPTY;
        let b1 = (h & 255) as usize;
        let b2 = ((h >> 17) & 255) as usize;
        b.0[b1 >> 6] |= 1u64 << (b1 & 63);
        b.0[b2 >> 6] |= 1u64 << (b2 & 63);
        b
    }

    /// True when every bit of `need` is also set here.
    #[inline]
    pub(crate) fn contains(&self, need: &Bloom) -> bool {
        (self.0[0] & need.0[0]) == need.0[0]
            && (self.0[1] & need.0[1]) == need.0[1]
            && (self.0[2] & need.0[2]) == need.0[2]
            && (self.0[3] & need.0[3]) == need.0[3]
    }
}

impl std::ops::BitOrAssign for Bloom {
    #[inline]
    fn bitor_assign(&mut self, o: Bloom) {
        self.0[0] |= o.0[0];
        self.0[1] |= o.0[1];
        self.0[2] |= o.0[2];
        self.0[3] |= o.0[3];
    }
}

/// Attribute values longer than this are not put in the filter (only the name is), so huge
/// `style`/`href`/`data-*` values cost nothing to hash. The selector side uses the same cap.
const BLOOM_ATTR_VALUE_MAX: usize = 64;

#[inline]
fn bloom_hash_bytes(salt: u64, bytes: impl Iterator<Item = u8>) -> Bloom {
    let mut h = 0xcbf29ce484222325u64 ^ salt;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    // Final mix so the two bit positions are well spread over 256 bits.
    h ^= h >> 29;
    h = h.wrapping_mul(0xbf58476d1ce4e5b9);
    h ^= h >> 32;
    Bloom::from_hash(h)
}

#[inline]
fn bloom_tag(tag: &str) -> Bloom {
    bloom_hash_bytes(1, tag.bytes().map(|b| b.to_ascii_lowercase()))
}

#[inline]
fn bloom_id(id: &str) -> Bloom {
    bloom_hash_bytes(2, id.bytes())
}

#[inline]
fn bloom_class(cls: &str) -> Bloom {
    bloom_hash_bytes(3, cls.bytes())
}

/// Attribute names match case-insensitively, so the name is lowercased.
#[inline]
fn bloom_attr_name(name: &str) -> Bloom {
    bloom_hash_bytes(4, name.bytes().map(|b| b.to_ascii_lowercase()))
}

/// `[name="value"]` matches the value exactly, so only the name is lowercased.
#[inline]
fn bloom_attr_value(name: &str, value: &str) -> Bloom {
    bloom_hash_bytes(
        5,
        name.bytes()
            .map(|b| b.to_ascii_lowercase())
            .chain(std::iter::once(b'='))
            .chain(value.bytes()),
    )
}

pub(crate) fn selector_ancestor_bloom(selector: &Selector) -> Bloom {
    let mut mask = Bloom::EMPTY;
    for seg in &selector.ancestors {
        if !matches!(seg.combinator, Combinator::Descendant | Combinator::Child) {
            continue;
        }
        for s in &seg.simple_selectors {
            match s {
                SimpleSelector::Tag(t) if t != "*" => mask |= bloom_tag(t),
                SimpleSelector::Id(id) => mask |= bloom_id(id),
                SimpleSelector::Class(c) => mask |= bloom_class(c),
                SimpleSelector::Attribute { name, op, value, case_insensitive } => {
                    // Every attribute selector needs the attribute to exist.
                    mask |= bloom_attr_name(name);
                    if *op == AttrOp::Exact
                        && !*case_insensitive
                        && let Some(v) = value
                        && v.len() <= BLOOM_ATTR_VALUE_MAX
                    {
                        mask |= bloom_attr_value(name, v);
                    }
                }
                _ => {}
            }
        }
    }
    mask
}

pub(crate) fn element_bloom_bits(dom: &DomTree, node_id: Id<Node>) -> Bloom {
    let Some(node) = dom.get_node(node_id) else {
        return Bloom::EMPTY;
    };
    let NodeData::Element(ref elem) = node.data else {
        return Bloom::EMPTY;
    };
    let mut mask = bloom_tag(&elem.tag_name);
    for (k, v) in &elem.attributes {
        mask |= bloom_attr_name(k);
        if v.len() <= BLOOM_ATTR_VALUE_MAX {
            mask |= bloom_attr_value(k, v);
        }
        if k.eq_ignore_ascii_case("id") {
            if !v.is_empty() {
                mask |= bloom_id(v);
            }
        } else if k.eq_ignore_ascii_case("class") {
            for cls in v.split_ascii_whitespace() {
                mask |= bloom_class(cls);
            }
        }
    }
    mask
}

#[derive(Default)]
struct RuleBucket<'a> {
    by_id: HashMap<&'a str, Vec<IndexedSelector<'a>>>,
    by_class: HashMap<&'a str, Vec<IndexedSelector<'a>>>,
    by_tag: HashMap<String, Vec<IndexedSelector<'a>>>,
    by_attr: HashMap<String, Vec<IndexedSelector<'a>>>,
    universal: Vec<IndexedSelector<'a>>,
    total: usize,
}

impl<'a> RuleBucket<'a> {
    fn insert(&mut self, entry: IndexedSelector<'a>) {
        self.total += 1;
        let subject = &entry.selector.simple_selectors;
        if let Some(id_str) = subject.iter().find_map(|s| match s {
            SimpleSelector::Id(id) => Some(id.as_str()),
            _ => None,
        }) {
            self.by_id.entry(id_str).or_default().push(entry);
            return;
        }
        if let Some(cls_str) = subject.iter().find_map(|s| match s {
            SimpleSelector::Class(c) => Some(c.as_str()),
            _ => None,
        }) {
            self.by_class.entry(cls_str).or_default().push(entry);
            return;
        }
        if let Some(tag_str) = subject.iter().find_map(|s| match s {
            SimpleSelector::Tag(t) => Some(t.to_ascii_lowercase()),
            _ => None,
        }) {
            self.by_tag.entry(tag_str).or_default().push(entry);
            return;
        }
        if let Some(attr_name) = subject.iter().find_map(|s| match s {
            SimpleSelector::Attribute { name, .. } => Some(name.to_ascii_lowercase()),
            _ => None,
        }) {
            self.by_attr.entry(attr_name).or_default().push(entry);
            return;
        }
        self.universal.push(entry);
    }

    /// Rules whose subject could match `node_id`, by reference (a candidate list can run
    /// to thousands of rules on big design-system sheets; copying each rule per element
    /// was the single biggest cost of styling). Rules whose ancestor bloom mask cannot be
    /// satisfied by `ancestor_bloom` are skipped here already.
    fn collect_candidates<'r>(
        &'r self,
        dom: &DomTree,
        node_id: Id<Node>,
        ancestor_bloom: Bloom,
        out: &mut Vec<&'r IndexedSelector<'a>>,
    ) {
        out.clear();
        if self.total == 0 {
            return;
        }
        let passes = |e: &&IndexedSelector<'a>| ancestor_bloom.contains(&e.ancestor_bloom);
        out.extend(self.universal.iter().filter(passes));

        let Some(node) = dom.get_node(node_id) else {
            return;
        };
        let NodeData::Element(ref elem) = node.data else {
            return;
        };
        if let Some(entries) = self.by_tag.get(elem.tag_name.as_str()) {
            out.extend(entries.iter().filter(passes));
        }
        let check_attrs = !self.by_attr.is_empty();
        for (k, v) in &elem.attributes {
            if check_attrs {
                let kl = k.to_ascii_lowercase();
                if let Some(entries) = self.by_attr.get(kl.as_str()) {
                    out.extend(entries.iter().filter(passes));
                }
            }
            if k.eq_ignore_ascii_case("id") {
                if let Some(entries) = self.by_id.get(v.as_str()) {
                    out.extend(entries.iter().filter(passes));
                }
            } else if k.eq_ignore_ascii_case("class") {
                let mut seen_cls: Vec<&str> = Vec::new();
                for cls in v.split_ascii_whitespace() {
                    if !seen_cls.contains(&cls) {
                        seen_cls.push(cls);
                        if let Some(entries) = self.by_class.get(cls) {
                            out.extend(entries.iter().filter(passes));
                        }
                    }
                }
            }
        }
    }
}

/// Subject-keyed CSS rule index separated into normal, `::before`, `::after`,
/// and `::placeholder` buckets with precomputed specificity and ancestor bloom masks.
struct RuleIndex<'a> {
    normal: RuleBucket<'a>,
    before: RuleBucket<'a>,
    after: RuleBucket<'a>,
    placeholder: RuleBucket<'a>,
    marker: RuleBucket<'a>,
}

impl<'a> RuleIndex<'a> {
    fn build(ua_sheet: &'a StyleSheet, author_sheets: &[&'a StyleSheet]) -> Self {
        let mut idx = Self {
            normal: RuleBucket::default(),
            before: RuleBucket::default(),
            after: RuleBucket::default(),
            placeholder: RuleBucket::default(),
            marker: RuleBucket::default(),
        };
        let mut order = 0usize;

        for rule in &ua_sheet.rules {
            for sel in &rule.selectors {
                idx.insert_selector(0, u32::MAX, order, sel, &rule.declarations, None, None);
            }
            order += 1;
        }

        // Build unified author cascade layer priority table in first-seen declaration order.
        // `@property` defaults sit at rank 0 so any explicit author layer or unlayered rule wins.
        // Layer names in first-seen order across the sheets.
        let mut seen: Vec<&'a str> = Vec::new();
        let mut seen_set: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
        for sheet in author_sheets {
            let names = sheet.layer_order.iter().map(String::as_str).chain(sheet.rules.iter().filter_map(|r| r.layer.as_deref()));
            for name in names {
                if seen_set.insert(name) {
                    seen.push(name);
                }
            }
        }
        let layer_ranks = layer_ranks_post_order(&seen);
        for sheet in author_sheets {
            for rule in &sheet.rules {
                let rank = rule
                    .layer
                    .as_deref()
                    .and_then(|l| layer_ranks.get(l).copied())
                    .unwrap_or(u32::MAX);
                for sel in &rule.selectors {
                    let scope = rule.scope.as_deref().map(|s| (s, sheet.implicit_scope_root.map(Id::from_raw)));
                    idx.insert_selector(1, rank, order, sel, &rule.declarations, rule.container.as_deref(), scope);
                }
                order += 1;
            }
        }
        idx
    }

    fn insert_selector(
        &mut self,
        origin: u8,
        layer_rank: u32,
        source_order: usize,
        selector: &'a Selector,
        declarations: &'a [Declaration],
        container: Option<&'a [ContainerQueryList]>,
        scope: Option<(&'a [nirvana_css::ast::ScopeBounds], Option<Id<Node>>)>,
    ) {
        let mut pseudo_el: Option<&str> = None;
        for s in &selector.simple_selectors {
            if let SimpleSelector::PseudoClass(p) = s
                && p.starts_with(':')
            {
                pseudo_el = Some(p.as_str());
                break;
            }
        }
        let entry = IndexedSelector {
            origin,
            layer_rank,
            source_order,
            specificity: selector.specificity(),
            ancestor_bloom: selector_ancestor_bloom(selector),
            selector,
            declarations,
            container,
            scope: scope.map(|(s, _)| s),
            implicit_root: scope.and_then(|(_, r)| r),
        };
        match pseudo_el {
            None => self.normal.insert(entry),
            Some(":before") => self.before.insert(entry),
            Some(":after") => self.after.insert(entry),
            Some(":placeholder" | ":-webkit-input-placeholder" | ":-moz-placeholder") => {
                self.placeholder.insert(entry);
            }
            Some(":marker") => self.marker.insert(entry),
            // Other unsupported pseudo-elements (::-webkit-scrollbar, ::selection, ...)
            // cannot match elements or generated content; drop them once at index time.
            Some(_) => {}
        }
    }
}

/// Persistent linked scope of inherited CSS custom properties (`--*`).
/// Avoids cloning `:root`'s hundreds of variables when a descendant overrides 1-2 variables.
#[derive(Default)]
struct VarScope {
    vars: HashMap<String, PropertyValue>,
    parent: Option<Arc<VarScope>>,
}

impl VarScope {
    fn get(&self, key: &str) -> Option<&PropertyValue> {
        let mut cur = Some(self);
        while let Some(scope) = cur {
            if let Some(v) = scope.vars.get(key) {
                return Some(v);
            }
            cur = scope.parent.as_deref();
        }
        None
    }
}

/// Computes the style tree for a DOM tree against User-Agent and author stylesheets
/// using default mobile viewport dimensions (`392x800`).
pub fn compute_styles(dom: &DomTree, stylesheets: &[&StyleSheet]) -> StyleTree {
    compute_styles_with_viewport(dom, stylesheets, 392.0, 800.0)
}

/// Computes the style tree for a DOM tree using live CSS viewport dimensions `(viewport_w, viewport_h)`
/// for `vw`/`vh` length resolution. Uses multi-threaded parallel subtree styling (`rayon`, Stylo-style)
/// on large documents and a sound sibling style-sharing cache for repeated elements.
pub fn compute_styles_with_viewport(
    dom: &DomTree,
    stylesheets: &[&StyleSheet],
    viewport_w: f32,
    viewport_h: f32,
) -> StyleTree {
    compute_styles_animated(dom, stylesheets, viewport_w, viewport_h, None, 0.0)
}

/// Like [`compute_styles_with_viewport`], sampling CSS animations and transitions at
/// `now_ms` on `timeline` (which remembers when each one started). Without a timeline
/// every animation is sampled at its start.
pub fn compute_styles_animated(
    dom: &DomTree,
    stylesheets: &[&StyleSheet],
    viewport_w: f32,
    viewport_h: f32,
    timeline: Option<&crate::animation::Timeline>,
    now_ms: f64,
) -> StyleTree {
    compute_styles_in_containers(dom, stylesheets, viewport_w, viewport_h, timeline, now_ms, None)
}

/// Like [`compute_styles_animated`], evaluating `@container` rules against the measured
/// sizes of query containers (`None`, or a container missing from the map, means
/// viewport-sized).
pub fn compute_styles_in_containers(
    dom: &DomTree,
    stylesheets: &[&StyleSheet],
    viewport_w: f32,
    viewport_h: f32,
    timeline: Option<&crate::animation::Timeline>,
    now_ms: f64,
    container_sizes: Option<Arc<ContainerSizes>>,
) -> StyleTree {
    compute_styles_scrolled(dom, stylesheets, viewport_w, viewport_h, timeline, now_ms, container_sizes, None)
}

/// Like [`compute_styles_in_containers`], sampling scroll-driven animations at the scroll
/// and view timelines measured in `scroll_timelines` (Scroll-driven Animations 1). The
/// snapshot also records which timelines this pass asked for
/// ([`crate::scroll_timeline::TimelineSnapshot::take_requests`]), so the caller can measure
/// them after layout and restyle when they moved.
#[allow(clippy::too_many_arguments)]
pub fn compute_styles_scrolled(
    dom: &DomTree,
    stylesheets: &[&StyleSheet],
    viewport_w: f32,
    viewport_h: f32,
    timeline: Option<&crate::animation::Timeline>,
    now_ms: f64,
    container_sizes: Option<Arc<ContainerSizes>>,
    scroll_timelines: Option<Arc<crate::scroll_timeline::TimelineSnapshot>>,
) -> StyleTree {
    let _cq_guard = ContainerSizeGuard::enter(container_sizes.clone());
    let has_keyframes = stylesheets.iter().any(|s| !s.keyframes.is_empty());
    let frame = (has_keyframes || timeline.is_some()).then(|| {
        crate::animation::AnimationFrame::new(stylesheets, now_ms, timeline).with_scroll_timelines(scroll_timelines)
    });
    let _anim_guard = crate::animation::FrameGuard::enter(frame.clone());
    let tree = compute_styles_inner(dom, stylesheets, viewport_w, viewport_h, frame.as_ref(), container_sizes);
    if let Some(f) = &frame {
        f.finish();
    }
    tree
}

fn compute_styles_inner(
    dom: &DomTree,
    stylesheets: &[&StyleSheet],
    viewport_w: f32,
    viewport_h: f32,
    frame: Option<&crate::animation::AnimationFrame>,
    container_sizes: Option<Arc<ContainerSizes>>,
) -> StyleTree {
    let _vp_guard = ViewportUnitGuard::enter(viewport_w, viewport_h, ROOT_FONT_SIZE_PX);
    let mut style_tree = StyleTree::default();
    style_tree.set_counter_styles_from(stylesheets);
    let ua_sheet = user_agent_stylesheet();
    let index = RuleIndex::build(ua_sheet, stylesheets);

    let root = dom.root_id();
    let empty_vars: Arc<VarScope> = Arc::new(VarScope::default());
    let mut parallel_tasks: Vec<StyleTask> =
        Vec::new();
    let use_parallel = dom.node_count() >= 256;

    // Walk shallow top levels (Document -> html -> body -> top-level blocks) sequentially,
    // then fan out independent top-level subtrees across CPU cores via `rayon`.
    let mut stack: Vec<DepthStyleTask> =
        vec![(root, None, Bloom::EMPTY, empty_vars, 0usize)];
    let mut candidates = Vec::with_capacity(64);
    let mut matched_buf: Vec<MatchedDecl> = Vec::with_capacity(64);

    while let Some((node_id, parent_arc, ancestor_bloom, inherited_vars, depth)) = stack.pop() {
        let is_elem = dom.node_type(node_id) == Some(NodeType::Element);
        let mut skip_children = false;
        let mut next_bloom = ancestor_bloom;
        let mut next_vars = inherited_vars.clone();
        let mut next_parent_arc = parent_arc.clone();

        if is_elem {
            let (computed, elem_vars) = compute_single_element_style(
                dom,
                node_id,
                parent_arc.as_deref(),
                ancestor_bloom,
                &index.normal,
                &mut candidates,
                &mut matched_buf,
                &inherited_vars,
            );
            next_vars = elem_vars;
            if parent_arc.is_none() {
                // The root element's font-size defines `rem` for everything below it.
                ACTIVE_REM_PX.with(|c| c.set(computed.font_size));
            }

            if let Some(tag) = dom.tag_name(node_id)
                // `<svg>` children are styled (CSS `fill`/`stroke` on paths); layout skips them.
                && (matches!(tag, "script" | "style" | "noscript")
                    || (tag == "template"
                        && dom.get_attribute(node_id, "shadowrootmode").is_none()
                        && dom.get_attribute(node_id, "shadowroot").is_none()))
            {
                skip_children = true;
            }

            let elem_arc = Arc::new(computed);
            style_tree.styles.insert(node_id, elem_arc.clone());

            if !skip_children {
                compute_pseudos_into(
                    dom,
                    node_id,
                    ancestor_bloom,
                    &index,
                    &mut candidates,
                    &mut matched_buf,
                    &elem_arc,
                    &next_vars,
                    &mut style_tree.pseudo,
                );
                next_bloom |= element_bloom_bits(dom, node_id);
            }
            next_parent_arc = Some(elem_arc);
        }

        if !skip_children {
            // Collect direct children in order
            let mut kids = Vec::new();
            let mut child_opt = dom.get_node(node_id).and_then(|n| n.first_child);
            while let Some(child) = child_opt {
                kids.push(child);
                child_opt = dom.get_node(child).and_then(|n| n.next_sibling);
            }
            if use_parallel && depth >= 2 && kids.len() >= 4 {
                for child in kids {
                    parallel_tasks.push((
                        child,
                        next_parent_arc.clone(),
                        next_bloom,
                        next_vars.clone(),
                    ));
                }
            } else {
                for child in kids.into_iter().rev() {
                    stack.push((
                        child,
                        next_parent_arc.clone(),
                        next_bloom,
                        next_vars.clone(),
                        depth + 1,
                    ));
                }
            }
        }
    }

    if !parallel_tasks.is_empty() {
        let root_rem = rem_px();
        let partial_results: Vec<SubtreeStyles> = parallel_tasks
            .par_iter()
            .map(|(root_child, parent_arc, bloom, vars)| {
                let _guard = ViewportUnitGuard::enter(viewport_w, viewport_h, root_rem);
                let _anim = crate::animation::FrameGuard::enter(frame.cloned());
                let _cq = ContainerSizeGuard::enter(container_sizes.clone());
                style_subtree_local(dom, *root_child, parent_arc.clone(), *bloom, vars.clone(), &index)
            })
            .collect();

        for (styles_vec, pseudos_vec) in partial_results {
            style_tree.styles.reserve(styles_vec.len());
            for (id, st) in styles_vec {
                style_tree.styles.insert(id, st);
            }
            for (k, st) in pseudos_vec {
                style_tree.pseudo.insert(k, st);
            }
        }
    }

    style_tree
}

#[allow(clippy::too_many_arguments)]
fn compute_pseudos_into<'r, 'a>(
    dom: &DomTree,
    node_id: Id<Node>,
    ancestor_bloom: Bloom,
    index: &'r RuleIndex<'a>,
    candidates: &mut Vec<&'r IndexedSelector<'a>>,
    matched_buf: &mut Vec<MatchedDecl<'a>>,
    elem_arc: &Arc<ComputedValues>,
    next_vars: &VarScope,
    pseudos_out: &mut nirvana_core::IdMap<(Id<Node>, PseudoKind), ComputedValues>,
) {
    if index.before.total > 0
        && let Some(style) = compute_pseudo_style(
            dom,
            node_id,
            ancestor_bloom,
            &index.before,
            candidates,
            matched_buf,
            Some(elem_arc.as_ref()),
            next_vars,
            None,
            1,
        )
        && style.content != ContentKind::None
    {
        pseudos_out.insert((node_id, PseudoKind::Before), style);
    }
    if index.after.total > 0
        && let Some(style) = compute_pseudo_style(
            dom,
            node_id,
            ancestor_bloom,
            &index.after,
            candidates,
            matched_buf,
            Some(elem_arc.as_ref()),
            next_vars,
            None,
            2,
        )
        && style.content != ContentKind::None
    {
        pseudos_out.insert((node_id, PseudoKind::After), style);
    }
    if index.placeholder.total > 0
        && dom.tag_name(node_id).is_some_and(|t| {
            t.eq_ignore_ascii_case("input") || t.eq_ignore_ascii_case("textarea")
        })
        && dom
            .get_attribute(node_id, "placeholder")
            .is_some_and(|p| !p.is_empty())
        && let Some(style) = compute_pseudo_style(
            dom,
            node_id,
            ancestor_bloom,
            &index.placeholder,
            candidates,
            matched_buf,
            Some(elem_arc.as_ref()),
            next_vars,
            Some(Rgba::new(115, 120, 130, 255)),
            3,
        )
    {
        pseudos_out.insert((node_id, PseudoKind::Placeholder), style);
    }
    // `::marker` styles only list items (CSS Lists 3 §3.1), and only when some rule
    // targets markers, so ordinary pages pay nothing for it.
    if index.marker.total > 0
        && elem_arc.display == Display::ListItem
        && let Some(style) = compute_pseudo_style(
            dom,
            node_id,
            ancestor_bloom,
            &index.marker,
            candidates,
            matched_buf,
            Some(elem_arc.as_ref()),
            next_vars,
            None,
            4,
        )
    {
        pseudos_out.insert((node_id, PseudoKind::Marker), style);
    }
}

/// One pending subtree: its root, the parent's style, the ancestor Bloom filter and the
/// inherited custom properties.
type StyleTask = (Id<Node>, Option<Arc<ComputedValues>>, Bloom, Arc<VarScope>);

/// A [`StyleTask`] with its depth in the tree.
type DepthStyleTask = (Id<Node>, Option<Arc<ComputedValues>>, Bloom, Arc<VarScope>, usize);

/// A subtree's element styles and its `::before`/`::after`-style pseudo-element styles.
type SubtreeStyles = (
    Vec<(Id<Node>, Arc<ComputedValues>)>,
    Vec<((Id<Node>, PseudoKind), ComputedValues)>,
);

/// Worker-local DFS traversal for a subtree executed in parallel via `rayon`.
fn style_subtree_local<'a>(
    dom: &DomTree,
    start_node: Id<Node>,
    start_parent: Option<Arc<ComputedValues>>,
    start_bloom: Bloom,
    start_vars: Arc<VarScope>,
    index: &RuleIndex<'a>,
) -> SubtreeStyles {
    let mut local_styles: Vec<(Id<Node>, Arc<ComputedValues>)> = Vec::with_capacity(32);
    let mut local_pseudos: nirvana_core::IdMap<(Id<Node>, PseudoKind), ComputedValues> = nirvana_core::IdMap::default();
    let mut candidates = Vec::with_capacity(64);
    let mut matched_buf: Vec<MatchedDecl> = Vec::with_capacity(64);
    let mut stack: Vec<StyleTask> =
        vec![(start_node, start_parent, start_bloom, start_vars)];

    while let Some((node_id, parent_arc, ancestor_bloom, inherited_vars)) = stack.pop() {
        let is_elem = dom.node_type(node_id) == Some(NodeType::Element);
        let mut skip_children = false;
        let mut next_bloom = ancestor_bloom;
        let mut next_vars = inherited_vars.clone();
        let mut next_parent_arc = parent_arc.clone();

        if is_elem {
            let (computed, elem_vars) = compute_single_element_style(
                dom,
                node_id,
                parent_arc.as_deref(),
                ancestor_bloom,
                &index.normal,
                &mut candidates,
                &mut matched_buf,
                &inherited_vars,
            );
            next_vars = elem_vars;
            if let Some(tag) = dom.tag_name(node_id)
                // `<svg>` children are styled (CSS `fill`/`stroke` on paths); layout skips them.
                && (matches!(tag, "script" | "style" | "noscript")
                    || (tag == "template"
                        && dom.get_attribute(node_id, "shadowrootmode").is_none()
                        && dom.get_attribute(node_id, "shadowroot").is_none()))
            {
                skip_children = true;
            }
            let elem_arc = Arc::new(computed);
            local_styles.push((node_id, elem_arc.clone()));
            if !skip_children {
                compute_pseudos_into(
                    dom,
                    node_id,
                    ancestor_bloom,
                    index,
                    &mut candidates,
                    &mut matched_buf,
                    &elem_arc,
                    &next_vars,
                    &mut local_pseudos,
                );
                next_bloom |= element_bloom_bits(dom, node_id);
            }
            next_parent_arc = Some(elem_arc);
        }

        if !skip_children {
            let mut child_opt = dom.get_node(node_id).and_then(|n| n.last_child);
            while let Some(child) = child_opt {
                stack.push((
                    child,
                    next_parent_arc.clone(),
                    next_bloom,
                    next_vars.clone(),
                ));
                child_opt = dom.get_node(child).and_then(|n| n.prev_sibling);
            }
        }
    }

    (local_styles, local_pseudos.into_iter().collect())
}

/// Computes the generated-content style of `::before` / `::after` for one element.
#[allow(clippy::too_many_arguments)]
fn compute_pseudo_style<'r, 'a>(
    dom: &DomTree,
    node_id: Id<Node>,
    ancestor_bloom: Bloom,
    bucket: &'r RuleBucket<'a>,
    candidates: &mut Vec<&'r IndexedSelector<'a>>,
    matched: &mut Vec<MatchedDecl<'a>>,
    parent_style: Option<&ComputedValues>,
    root_vars: &VarScope,
    seed_color: Option<Rgba>,
    pseudo_tag: u8,
) -> Option<ComputedValues> {
    bucket.collect_candidates(dom, node_id, ancestor_bloom, candidates);
    if candidates.is_empty() {
        return None;
    }
    matched.clear();
    // A pseudo-element's query containers start at its originating element.
    let pseudo_containers = parent_style.and_then(|p| child_container_chain(node_id, p));
    let _cq_units = ContainerUnitGuard::enter(pseudo_containers.as_ref());
    for entry in candidates.iter() {
        if !ancestor_bloom.contains(&entry.ancestor_bloom) {
            continue;
        }
        if let Some(queries) = entry.container
            && !container_queries_match(queries, pseudo_containers.as_ref())
        {
            continue;
        }
        let Some(proximity) = match_entry(dom, node_id, entry, true) else { continue };
        for decl in entry.declarations {
            matched.push(MatchedDecl {
                important: decl.important,
                origin: entry.origin,
                layer_rank: entry.layer_rank,
                specificity: entry.specificity,
                proximity,
                source_order: entry.source_order,
                decl,
            });
        }
    }
    if matched.is_empty() {
        return None;
    }
    matched.sort_by(compare_matched_decl);

    // The pseudo-element is a child of its originating element: it inherits only the
    // inherited properties (padding, borders, backgrounds etc. start at initial values).
    let mut computed = ComputedValues::default();
    if let Some(parent) = parent_style {
        inherit_from_parent(&mut computed, parent);
    }
    if let Some(c) = seed_color {
        computed.color = c;
    }
    computed.display = Display::Inline;
    computed.content = ContentKind::None;
    let font_size = computed.font_size;
    let local_vars: HashMap<String, PropertyValue> = HashMap::new();
    let ordered: Vec<&Declaration> = matched.iter().map(|m| m.decl).collect();
    apply_cascaded(&mut computed, &ordered, font_size, parent_style, &local_vars, root_vars);
    if computed.animation.is_some() || computed.transition.is_some() || crate::animation::has_script_animation((node_id.raw(), pseudo_tag)) {
        run_animations((node_id.raw(), pseudo_tag), &mut computed, &ordered, font_size, parent_style, &local_vars, root_vars);
    }
    Some(computed)
}

/// Applies cascade-sorted declarations to `computed`.
///
/// `font-size` is resolved first: every other `em`-relative value, and a unitless
/// `line-height`, depends on the element's final font size, whatever order the
/// winning declarations appear in.
/// Which sides (0 top, 1 right, 2 bottom, 3 left) a border property names.
fn border_sides(name: &str) -> &'static [usize] {
    if name.starts_with("border-top") {
        &[0]
    } else if name.starts_with("border-right") {
        &[1]
    } else if name.starts_with("border-bottom") {
        &[2]
    } else if name.starts_with("border-left") {
        &[3]
    } else {
        &[0, 1, 2, 3]
    }
}

fn apply_cascaded(
    computed: &mut ComputedValues,
    ordered: &[&Declaration],
    parent_font_size: f32,
    parent_style: Option<&ComputedValues>,
    local_vars: &HashMap<String, PropertyValue>,
    root_vars: &VarScope,
) {
    let mut font_dirty = false;
    let first_pass = |name: &str| {
        // `color` goes first too: `currentColor` in any other property means its value.
        // `direction` too: logical inline sides map to physical ones through it.
        name == "font-size" || name == "font-family" || name == "color-scheme" || name == "color" || name == "direction"
    };
    // `color-scheme` before everything: `color: CanvasText` and `light-dark()` read it.
    for decl in ordered.iter().filter(|d| d.name == "color-scheme") {
        apply_decl_with_vars(computed, decl, parent_font_size, parent_style, local_vars, root_vars, true);
    }
    for decl in ordered.iter().filter(|d| first_pass(&d.name) && d.name != "color-scheme") {
        font_dirty |= apply_decl_with_vars(computed, decl, parent_font_size, parent_style, local_vars, root_vars, true);
    }
    // Chromium's generic-monospace size: 13px where other text gets 16px.
    if let Some(base) = computed.keyword_font_size {
        let mono = computed
            .font_family
            .first()
            .is_some_and(|f| f.trim().eq_ignore_ascii_case("monospace"));
        computed.font_size = if mono { base * 13.0 / 16.0 } else { base };
    }
    // `ch`, `ex`, `cap` and `ic` measure this element's own font.
    ACTIVE_FONT.with(|f| {
        let mut f = f.borrow_mut();
        f.0 = Some(computed.font_family.clone());
        f.1 = computed.font_weight;
        f.2 = computed.font_style_italic;
    });
    // `lh` means this element's own line height, so settle `line-height` before the
    // lengths that may use it (`max-height: 3lh`). Inside `line-height` itself, `lh`
    // is the parent's line height.
    let parent_lh = parent_style.map_or(ROOT_FONT_SIZE_PX * 1.2, used_line_height_px);
    ACTIVE_LH_PX.with(|c| c.set(parent_lh));
    if let Some(decl) = ordered.iter().rev().find(|d| d.name == "line-height") {
        font_dirty |= apply_decl_with_vars(computed, decl, parent_font_size, parent_style, local_vars, root_vars, true);
    }
    ACTIVE_LH_PX.with(|c| c.set(used_line_height_px(computed)));
    for decl in ordered.iter().filter(|d| !first_pass(&d.name) && d.name != "line-height") {
        font_dirty |= apply_decl_with_vars(computed, decl, parent_font_size, parent_style, local_vars, root_vars, true);
    }
    computed.finalize_borders();
    if let Some(factor) = computed.line_height_factor {
        computed.line_height = (factor * computed.font_size).max(crate::values::LINE_HEIGHT_ZERO);
    }
    if font_dirty {
        computed.refresh_font();
    }
    // A vertical legacy WebKit box stacks its children like a block, and it is the one
    // place where `-webkit-line-clamp` works (CSS Overflow 4 §5.2: only with
    // `display: -webkit-box` and `-webkit-box-orient: vertical`).
    if computed.webkit_box != 0 && computed.webkit_box_vertical {
        computed.display = if computed.webkit_box == 2 { Display::InlineBlock } else { Display::Block };
        computed.flow_root = true;
        // There the prefixed property wins over `line-clamp`.
        if computed.webkit_line_clamp > 0 {
            computed.line_clamp = computed.webkit_line_clamp;
            computed.line_clamp_auto = false;
        }
    }
    // The legacy WebKit box aligns its children only by `-webkit-box-align`: an item's own
    // `align-self` has no effect there (Chrome and WebKit ignore it).
    // Its items grow and shrink only by `-webkit-box-flex` (0 by default), never by the
    // modern `flex-*` properties.
    if parent_style.is_some_and(|p| p.webkit_box != 0) {
        computed.align_self = AlignSelf::Auto;
        computed.align_self_safe = false;
        computed.flex_grow = computed.webkit_box_flex;
        computed.flex_shrink = computed.webkit_box_flex;
        computed.flex_shrink_zero = computed.webkit_box_flex <= 0.001;
        computed.flex_basis = Length::Auto;
    }
    computed.inline_before_blockify = matches!(
        computed.display,
        Display::Inline | Display::InlineBlock | Display::InlineFlex | Display::InlineGrid
    );
    // CSS Display 3 §2.7: the children of a flex or grid container are its items, and an
    // item's outer display is block. Without this a link or span in a nav bar that wrapped
    // onto two lines was painted line by line, like text, with no box of its own.
    if parent_style.is_some_and(|p| p.display.is_flex() || p.display.is_grid()) {
        computed.display = match computed.display {
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            other => other,
        };
    }
    // CSS 2.1 §9.7: absolute/fixed positioning blockifies display (unless display: none/contents).
    if matches!(computed.position, Position::Absolute | Position::Fixed) {
        computed.display = match computed.display {
            Display::Inline | Display::InlineBlock | Display::TableRow | Display::TableCell => {
                Display::Block
            }
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            other => other,
        };
    } else if computed.float_mode != FloatMode::None {
        computed.display = match computed.display {
            // CSS 2.1 §9.7: a float is a block box (a floated inline-table is a table).
            Display::Inline | Display::InlineBlock => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            other => other,
        };
    }
    // `background-clip: text` + transparent fill + gradient: resolve a crisp gradient stop fill so
    // gradient-clipped text (including nested spans via inherited `text_fill_color`) never disappears.
    if computed.background_clip_text
        && (computed.text_fill_color.is_some_and(|c| c.a == 0) || computed.color.a == 0)
        && let Some(ref g) = computed.background_image
        && let Some(first) = g.stops.first()
    {
        computed.text_fill_color = Some(first.color);
    }
}

#[allow(clippy::too_many_arguments)]
/// Samples the element's CSS animations and transitions on top of its cascaded values.
fn run_animations(
    target: crate::animation::AnimTarget,
    computed: &mut ComputedValues,
    ordered: &[&Declaration],
    parent_font_size: f32,
    parent_style: Option<&ComputedValues>,
    local_vars: &HashMap<String, PropertyValue>,
    root_vars: &VarScope,
) {
    let important: Vec<&str> = ordered.iter().filter(|d| d.important).map(|d| d.name.as_str()).collect();
    let apply = |cv: &mut ComputedValues, d: &Declaration| {
        let font = apply_decl_with_vars(cv, d, parent_font_size, parent_style, local_vars, root_vars, true);
        cv.finalize_borders();
        if font {
            cv.refresh_font();
        }
    };
    let is_important = |name: &str| important.contains(&name);
    let cascade = crate::animation::ElementCascade { apply: &apply, important: &is_important };
    crate::animation::animate_element(target, computed, &cascade);
}

#[allow(clippy::too_many_arguments)]
fn compute_single_element_style<'r, 'a>(
    dom: &DomTree,
    node_id: Id<Node>,
    parent_style: Option<&ComputedValues>,
    ancestor_bloom: Bloom,
    bucket: &'r RuleBucket<'a>,
    candidates: &mut Vec<&'r IndexedSelector<'a>>,
    matched: &mut Vec<MatchedDecl<'a>>,
    inherited_vars: &Arc<VarScope>,
) -> (ComputedValues, Arc<VarScope>) {
    let mut computed = ComputedValues::default();

    let parent_font_size = if let Some(parent) = parent_style {
        inherit_from_parent(&mut computed, parent);
        parent.font_size
    } else {
        ROOT_FONT_SIZE_PX
    };

    if let Some(parent) = parent_style
        && let Some(parent_node) = parent_element(dom, node_id)
    {
        computed.query_containers = child_container_chain(parent_node, parent);
    }
    let _cq_units = ContainerUnitGuard::enter(computed.query_containers.as_ref());

    bucket.collect_candidates(dom, node_id, ancestor_bloom, candidates);
    matched.clear();

    for entry in candidates.iter() {
        if !ancestor_bloom.contains(&entry.ancestor_bloom) {
            continue;
        }
        if let Some(queries) = entry.container
            && !container_queries_match(queries, computed.query_containers.as_ref())
        {
            continue;
        }
        if let Some(proximity) = match_entry(dom, node_id, entry, false) {
            for decl in entry.declarations {
                matched.push(MatchedDecl {
                    important: decl.important,
                    origin: entry.origin,
                    layer_rank: entry.layer_rank,
                    specificity: entry.specificity,
                    proximity,
                    source_order: entry.source_order,
                    decl,
                });
            }
        }
    }

    matched.sort_by(compare_matched_decl);

    let split_idx = matched.partition_point(|d| !d.important);
    let (normal, important) = matched.split_at(split_idx);

    let mut local_vars: HashMap<String, PropertyValue> = HashMap::new();

    let mut inline_important = Vec::new();
    let inline_normal = if let Some(style_attr) = dom.get_attribute(node_id, "style") {
        let mut norm = Vec::new();
        for decl in nirvana_css::parse_inline_declarations(style_attr) {
            if decl.important {
                inline_important.push(decl);
            } else {
                norm.push(decl);
            }
        }
        norm
    } else {
        Vec::new()
    };

    // Pass 1: Collect CSS custom properties (--*) from matched rules & inline style
    let mut record_var = |decl: &Declaration| {
        if decl.name.starts_with("--") {
            let key = decl.name.to_ascii_lowercase();
            // CSS Variables 1 §2.4 / Cascade 4 §7.3: `inherit`, `unset` and `revert` on a
            // custom property take the parent's value (custom properties inherit), so the
            // element's own earlier value is dropped. `initial` stays as the
            // guaranteed-invalid value, which `var()` treats as missing.
            if let PropertyValue::Keyword(k) = &decl.value
                && matches!(k.trim().to_ascii_lowercase().as_str(), "inherit" | "unset" | "revert" | "revert-layer")
            {
                local_vars.remove(&key);
                return;
            }
            local_vars.insert(key, decl.value.clone());
        }
    };
    for item in normal {
        record_var(item.decl);
    }
    for decl in &inline_normal {
        record_var(decl);
    }
    for item in important {
        record_var(item.decl);
    }
    for decl in &inline_important {
        record_var(decl);
    }

    let root_vars: &VarScope = inherited_vars.as_ref();

    // Pass 2: Apply declarations in cascade order, resolving var(--x) against local & root vars
    // HTML presentational hints sit between the UA sheet and author rules.
    let hints = crate::lists::presentational_list_hints(dom, node_id);
    let ua_end = normal.partition_point(|m| m.origin == 0);
    let mut ordered: Vec<&Declaration> = normal[..ua_end]
        .iter()
        .map(|m| m.decl)
        .chain(hints.iter())
        .chain(normal[ua_end..].iter().map(|m| m.decl))
        .chain(inline_normal.iter())
        .chain(important.iter().map(|m| m.decl))
        .chain(inline_important.iter())
        .collect();
    if ordered.iter().any(|d| rollback_keyword(d).is_some()) {
        // Where each declaration sits in the cascade, in the same order as `ordered`:
        // (UA origin?, layer rank). Hints rank below every author layer.
        let keys: Vec<(bool, u32)> = normal[..ua_end]
            .iter()
            .map(|m| (true, m.layer_rank))
            .chain(hints.iter().map(|_| (false, 0)))
            .chain(normal[ua_end..].iter().map(|m| (m.origin == 0, m.layer_rank)))
            .chain(inline_normal.iter().map(|_| (false, u32::MAX)))
            .chain(important.iter().map(|m| (m.origin == 0, m.layer_rank)))
            .chain(inline_important.iter().map(|_| (false, u32::MAX)))
            .collect();
        ordered = resolve_rollbacks(&ordered, &keys);
    }
    // `sibling-index()` / `sibling-count()`: substitute this element's numbers and re-parse.
    let counted: Vec<(usize, Vec<Declaration>)>;
    if ordered.iter().any(|d| uses_tree_counting(&d.value))
        || local_vars.values().any(uses_tree_counting)
    {
        let (index, count) = sibling_position(dom, node_id);
        for v in local_vars.values_mut() {
            if let PropertyValue::Keyword(k) = v
                && let Some(text) = substitute_tree_counting(k, index, count)
            {
                *k = text;
            }
        }
        counted = ordered
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let PropertyValue::Keyword(k) = &d.value else { return None };
                let text = substitute_tree_counting(k, index, count)?;
                let css = format!("{}: {}{}", d.name, text, if d.important { " !important" } else { "" });
                Some((i, nirvana_css::parse_inline_declarations(&css)))
            })
            .collect();
        let mut rebuilt: Vec<&Declaration> = Vec::with_capacity(ordered.len());
        let mut next = counted.iter().peekable();
        for (i, d) in ordered.iter().enumerate() {
            match next.peek() {
                Some((j, repl)) if *j == i => {
                    rebuilt.extend(repl.iter());
                    next.next();
                }
                _ => rebuilt.push(d),
            }
        }
        ordered = rebuilt;
    }
    apply_cascaded(&mut computed, &ordered, parent_font_size, parent_style, &local_vars, root_vars);
    // CSS UI 4 §5.2.2: an author's background or border on a widget that can fall back
    // to a primitive look makes it draw that way, as `appearance: none` does.
    if !computed.appearance_none
        && devolvable_widget(dom, node_id)
        && normal[ua_end..]
            .iter()
            .map(|m| m.decl)
            .chain(inline_normal.iter())
            .chain(important.iter().filter(|m| m.origin != 0).map(|m| m.decl))
            .chain(inline_important.iter())
            .any(|d| disables_appearance(&d.name) && rollback_keyword(d).is_none())
    {
        computed.appearance_none = true;
    }

    apply_html_presentational_attrs(dom, node_id, &mut computed);
    resolve_svg_paints(dom, node_id, &mut computed, &local_vars, root_vars);
    if computed.animation.is_some() || computed.transition.is_some() || crate::animation::has_script_animation((node_id.raw(), 0)) {
        run_animations((node_id.raw(), 0), &mut computed, &ordered, parent_font_size, parent_style, &local_vars, root_vars);
    }
    computed.svg_inner = dom.namespace(node_id) == Some(nirvana_dom::node::Namespace::Svg)
        && dom.parent(node_id).and_then(|p| dom.namespace(p)) == Some(nirvana_dom::node::Namespace::Svg);

    if computed.transform_offscreen && computed.position == Position::Fixed {
        computed.offscreen_hidden = true;
    }
    fold_individual_transforms(&mut computed);
    // Hide CSS visually-hidden / .sr-only / 1px skip-link elements cleanly
    if let (Length::Px(w), Length::Px(h)) = (computed.width, computed.height)
        && w <= 2.0
        && h <= 2.0
        && (computed.position != Position::Static || computed.overflow_hidden)
    {
        computed.offscreen_hidden = true;
    }
    // `visibility: hidden` keeps the box in layout (CSS 2.1 §11.2): measurement probes
    // read its size, and a `visibility: visible` child still paints. The painter skips
    // the hidden box itself.
    // Off-screen `.sr-only` / skip-link detection: only hide when `left`/`top` pushes the
    // element far off-screen WITHOUT a matching opposite `right`/`bottom` (symmetric
    // `top: -9999px; bottom: -9999px; left: -9999px; right: -9999px; margin: auto` is a
    // standard CSS 2.1 §10.3.7 image centering trick used by YouTube thumbnails!).
    if matches!(computed.left, Length::Px(px) if px <= -1000.0)
        && matches!(computed.right, Length::Auto)
    {
        computed.offscreen_hidden = true;
    }
    if matches!(computed.top, Length::Px(px) if px <= -1000.0)
        && matches!(computed.bottom, Length::Auto)
    {
        computed.offscreen_hidden = true;
    }
    if matches!(computed.margin_left, Length::Px(px) if px <= -1000.0) {
        computed.offscreen_hidden = true;
    }
    if matches!(computed.left, Length::Percent(pct) if pct <= -95.0)
        && matches!(computed.right, Length::Auto)
    {
        computed.offscreen_hidden = true;
    }
    if matches!(computed.top, Length::Percent(pct) if pct <= -95.0)
        && matches!(computed.bottom, Length::Auto)
    {
        computed.offscreen_hidden = true;
    }

    let next_vars = if local_vars.is_empty() {
        inherited_vars.clone()
    } else {
        Arc::new(VarScope {
            vars: local_vars,
            parent: Some(inherited_vars.clone()),
        })
    };

    (computed, next_vars)
}

fn apply_html_presentational_attrs(
    dom: &DomTree,
    node_id: Id<Node>,
    computed: &mut ComputedValues,
) {
    // `hidden` is the UA style sheet's `[hidden]` rule (HTML §15.3.1), which author CSS
    // may override like any other; forcing `display: none` here beat every author rule
    // and made `hidden="until-found"` disappear instead of keeping its box.
    // `<table align>` places the table itself (handled below), not its text.
    if let Some(align) = dom.get_attribute(node_id, "align")
        && !dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("table"))
    {
        match align.to_ascii_lowercase().as_str() {
            "center" => computed.text_align = TextAlign::Center,
            "right" => computed.text_align = TextAlign::Right,
            "left" => computed.text_align = TextAlign::Left,
            _ => {}
        }
    }
    if let Some(dir) = dom.get_attribute(node_id, "dir") {
        match dir.trim().to_ascii_lowercase().as_str() {
            "rtl" => computed.direction = Direction::Rtl,
            "ltr" => computed.direction = Direction::Ltr,
            _ => {}
        }
    }
    // `width="100%"` / `height="50%"` on replaced elements are percentage hints. Pixel
    // values are handled by layout as intrinsic sizes.
    if dom.tag_name(node_id).is_some_and(|t| {
        matches!(
            t.to_ascii_lowercase().as_str(),
            "img" | "video" | "canvas" | "iframe" | "embed" | "object"
        )
    }) {
        let pct = |name: &str| {
            dom.get_attribute(node_id, name)
                .and_then(|v| v.trim().strip_suffix('%').and_then(|n| n.trim().parse::<f32>().ok()))
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        if matches!(computed.width, Length::Auto)
            && let Some(p) = pct("width")
        {
            computed.width = Length::Percent(p);
        }
        if matches!(computed.height, Length::Auto)
            && let Some(p) = pct("height")
        {
            computed.height = Length::Percent(p);
        }
    }
    // Table presentational hints (HTML §15.3.9): `width` / `height` on tables and cells,
    // `align` on tables, and `cellpadding` on a table for its cells. Author CSS wins: a hint
    // only fills a value that is still at its default.
    let tag_lc = dom.tag_name(node_id).map(|t| t.to_ascii_lowercase());
    if let Some(tag) = tag_lc.as_deref()
        && matches!(tag, "table" | "td" | "th" | "col" | "colgroup" | "tr")
    {
        let dim = |name: &str| -> Option<Length> {
            let v = dom.get_attribute(node_id, name)?;
            let v = v.trim();
            if let Some(p) = v.strip_suffix('%') {
                return p.trim().parse::<f32>().ok().filter(|p| p.is_finite() && *p > 0.0).map(Length::Percent);
            }
            let digits: String = v.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
            digits.parse::<f32>().ok().filter(|p| p.is_finite() && *p > 0.0).map(Length::Px)
        };
        if tag != "tr" && matches!(computed.width, Length::Auto)
            && let Some(w) = dim("width")
        {
            computed.width = w;
        }
        if tag != "col" && tag != "colgroup" && matches!(computed.height, Length::Auto)
            && let Some(h) = dim("height")
        {
            computed.height = h;
        }
        if tag == "table"
            && let Some(a) = dom.get_attribute(node_id, "align")
        {
            match a.trim().to_ascii_lowercase().as_str() {
                "center" => {
                    computed.margin_left = Length::Auto;
                    computed.margin_right = Length::Auto;
                }
                "right" if computed.float_mode == FloatMode::None => computed.float_mode = FloatMode::Right,
                "left" if computed.float_mode == FloatMode::None => computed.float_mode = FloatMode::Left,
                _ => {}
            }
        }
        // HTML §15.3.8: `<table border=N>` draws an N px grey outset border, and each cell of
        // such a table a 1px grey inset one, unless author rules styled those borders.
        let border_attr = |table: Id<Node>| -> Option<f32> {
            let v = dom.get_attribute(table, "border")?;
            let v = v.trim();
            if v.is_empty() {
                return Some(1.0);
            }
            let digits: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<f32>().ok().filter(|n| n.is_finite())
        };
        let no_author_border = computed.border_styles.iter().all(|s| *s == BorderStyle::None);
        let grey = Some(Rgba::new(128, 128, 128, 255));
        if tag == "table"
            && no_author_border
            && let Some(n) = border_attr(node_id).filter(|n| *n > 0.0)
        {
            computed.border_styles = [BorderStyle::Outset; 4];
            computed.border_spec_widths = [n.min(1000.0); 4];
            computed.border_colors = [grey; 4];
            computed.finalize_borders();
        }
        if matches!(tag, "td" | "th")
            && no_author_border
            && let Some(table) = {
                let mut cur = dom.parent(node_id);
                let mut found = None;
                while let Some(id) = cur {
                    if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("table")) {
                        found = Some(id);
                        break;
                    }
                    cur = dom.parent(id);
                }
                found
            }
            && border_attr(table).is_some_and(|n| n > 0.0)
        {
            computed.border_styles = [BorderStyle::Inset; 4];
            computed.border_spec_widths = [1.0; 4];
            computed.border_colors = [grey; 4];
            computed.finalize_borders();
        }
        // `cellspacing` maps to `border-spacing` unless an author rule changed the 2px default.
        if tag == "table"
            && computed.border_spacing_h == 2.0
            && computed.border_spacing_v == 2.0
            && let Some(cs) = dom.get_attribute(node_id, "cellspacing")
            && let Ok(px) = cs.trim().trim_end_matches("px").parse::<f32>()
            && px.is_finite()
            && px >= 0.0
        {
            computed.border_spacing_h = px;
            computed.border_spacing_v = px;
        }
        if matches!(tag, "td" | "th")
            && let Some(table) = {
                let mut cur = dom.parent(node_id);
                let mut found = None;
                while let Some(id) = cur {
                    if dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("table")) {
                        found = Some(id);
                        break;
                    }
                    cur = dom.parent(id);
                }
                found
            }
            && let Some(cp) = dom.get_attribute(table, "cellpadding")
            && let Ok(px) = cp.trim().trim_end_matches("px").parse::<f32>()
            && px.is_finite()
            && px >= 0.0
            && computed.padding_top == Length::Px(1.0)
            && computed.padding_right == Length::Px(1.0)
            && computed.padding_bottom == Length::Px(1.0)
            && computed.padding_left == Length::Px(1.0)
        {
            computed.padding_top = Length::Px(px);
            computed.padding_right = Length::Px(px);
            computed.padding_bottom = Length::Px(px);
            computed.padding_left = Length::Px(px);
        }
    }
    // `<br clear="all">` (HTML §15.3.4): the line after the break starts below floats.
    if computed.clear == ClearMode::None
        && dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("br"))
        && let Some(v) = dom.get_attribute(node_id, "clear")
    {
        computed.clear = match v.trim().to_ascii_lowercase().as_str() {
            "all" | "both" => ClearMode::Both,
            "left" => ClearMode::Left,
            "right" => ClearMode::Right,
            _ => ClearMode::None,
        };
    }
    if computed.background_color.a == 0
        && let Some(bg) = dom.get_attribute(node_id, "bgcolor")
        && let Ok(c) = Rgba::from_hex(bg.trim())
    {
        computed.background_color = c;
    }
}

fn is_single_var_call(trimmed: &str) -> bool {
    let Some(after) = trimmed.strip_prefix("var(") else {
        return false;
    };
    let mut depth = 1usize;
    for (idx, ch) in after.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return idx + 1 == after.len();
                }
            }
            _ => {}
        }
    }
    false
}

/// Finishes SVG `fill` / `stroke`: a presentation attribute written with `var()`
/// (`<svg fill="var(--masthead-nav-link-text)">`) is resolved like CSS, and
/// `currentColor` becomes this element's computed `color`.
fn resolve_svg_paints(
    dom: &DomTree,
    node_id: Id<Node>,
    computed: &mut ComputedValues,
    local_vars: &HashMap<String, PropertyValue>,
    root_vars: &VarScope,
) {
    for attr in ["fill", "stroke", "stop-color"] {
        let slot_empty = match attr {
            "fill" => computed.svg_fill.is_none(),
            "stroke" => computed.svg_stroke.is_none(),
            _ => computed.svg_stop_color.is_none(),
        };
        if slot_empty
            && let Some(raw) = dom.get_attribute(node_id, attr)
            && raw.contains("var(")
            && let Some(v) = resolve_var_value(attr, &PropertyValue::Keyword(raw.trim().to_string()), local_vars, root_vars)
        {
            let paint = match v {
                PropertyValue::Color(c) => Some(format!("rgba({},{},{},{})", c.r, c.g, c.b, c.a as f32 / 255.0)),
                PropertyValue::Keyword(k) if !k.contains("var(") => Some(k.trim().to_string()),
                _ => None,
            };
            match attr {
                "fill" => computed.svg_fill = paint,
                "stroke" => computed.svg_stroke = paint,
                _ => computed.svg_stop_color = paint,
            }
        }
    }
    let c = computed.color;
    let current = format!("rgba({},{},{},{})", c.r, c.g, c.b, c.a as f32 / 255.0);
    for slot in [&mut computed.svg_fill, &mut computed.svg_stroke, &mut computed.svg_stop_color] {
        if slot.as_deref().is_some_and(|p| p.eq_ignore_ascii_case("currentcolor")) {
            *slot = Some(current.clone());
        }
    }
}

fn resolve_var_value(
    prop_name: &str,
    val: &PropertyValue,
    local_vars: &HashMap<String, PropertyValue>,
    root_vars: &VarScope,
) -> Option<PropertyValue> {
    let mut cur = val.clone();
    for _ in 0..8 {
        let PropertyValue::Keyword(ref k) = cur else {
            return Some(cur);
        };
        let trimmed = k.trim();
        if !is_single_var_call(trimmed) {
            return Some(cur);
        }
        let inner = &trimmed[4..trimmed.len() - 1];
        let mut parts = inner.splitn(2, ',');
        let var_name = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let fallback_str = parts.next().map(str::trim);
        if !var_name.starts_with("--") {
            return None;
        }
        // `--x: initial` is the guaranteed-invalid value: `var(--x, fallback)` uses the
        // fallback, as for a property that was never set.
        if let Some(next_val) = local_vars
            .get(&var_name)
            .or_else(|| root_vars.get(&var_name))
            .filter(|v| !matches!(v, PropertyValue::Keyword(k) if k.trim().eq_ignore_ascii_case("initial")))
        {
            cur = next_val.clone();
            continue;
        }
        if let Some(fb) = fallback_str
            && !fb.is_empty()
        {
            if is_single_var_call(fb) {
                cur = PropertyValue::Keyword(fb.to_string());
                continue;
            }
            if fb.contains("var(") {
                return Some(PropertyValue::Keyword(fb.to_string()));
            }
            let parse_prop = if prop_name.is_empty() { "color" } else { prop_name };
            let parsed = nirvana_css::parse_inline_declarations(&format!("{parse_prop}: {fb}"));
            // A shorthand fallback (`font: var(--x, italic 700 20px/2 serif)`, `margin:
            // var(--m, 1px 2px)`) parses into several longhands: hand back the text so the
            // caller parses and applies all of them, not only the first.
            if parsed.len() == 1
                && let Some(decl) = parsed.into_iter().next()
            {
                cur = decl.value;
                continue;
            }
            return Some(PropertyValue::Keyword(fb.to_string()));
        }
        return None;
    }
    Some(cur)
}

/// `color-mix()` text with each `currentColor` replaced by `current`, or `None` when the text
/// is not a mix that names `currentColor`.
fn substitute_current_color_in_mix(text: &str, current: Rgba) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if !lower.contains("color-mix(") || !lower.contains("currentcolor") {
        return None;
    }
    let rgba = format!(
        "rgba({}, {}, {}, {})",
        current.r,
        current.g,
        current.b,
        f32::from(current.a) / 255.0
    );
    let mut out = String::with_capacity(text.len() + 16);
    let mut i = 0;
    while let Some(pos) = lower[i..].find("currentcolor") {
        out.push_str(&text[i..i + pos]);
        out.push_str(&rgba);
        i += pos + "currentcolor".len();
    }
    out.push_str(&text[i..]);
    Some(out)
}

/// Replaces every `var(--x[, fallback])` in `expr` with the variable's value as CSS text.
fn expand_vars_to_css(
    prop_name: &str,
    expr: &str,
    local_vars: &HashMap<String, PropertyValue>,
    root_vars: &VarScope,
    depth: u8,
) -> Option<String> {
    if depth >= 8 {
        return None;
    }
    let mut expanded = String::with_capacity(expr.len());
    let mut rest = expr.trim();
    while let Some(idx) = rest.find("var(") {
        expanded.push_str(&rest[..idx]);
        let after = &rest[idx + 4..];
        let mut pdepth = 1usize;
        let mut close = None;
        for (i, ch) in after.char_indices() {
            match ch {
                '(' => pdepth += 1,
                ')' => {
                    pdepth -= 1;
                    if pdepth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close?;
        let var_expr = PropertyValue::Keyword(format!("var({})", &after[..close]));
        let val = resolve_var_value(prop_name, &var_expr, local_vars, root_vars)?;
        let css = match &val {
            PropertyValue::Keyword(inner) if inner.contains("var(") => {
                expand_vars_to_css(prop_name, inner, local_vars, root_vars, depth + 1)?
            }
            other => value_to_css(other)?,
        };
        expanded.push_str(&css);
        rest = &after[close + 1..];
    }
    expanded.push_str(rest);
    Some(expanded)
}

/// What a `will-change` value promises (CSS Will Change 1 §3): whether a named property
/// would create a stacking context at a non-initial value, and whether one would create
/// a Backdrop Root (Filter Effects 2 §3.1). `auto`, CSS-wide keywords and anything that
/// is not a comma-separated list of identifiers promise nothing.
pub fn will_change_flags(value: &str) -> (bool, bool) {
    let mut stacking = false;
    let mut root = false;
    for item in value.split(',') {
        let name = item.trim().to_ascii_lowercase();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return (false, false);
        }
        match name.as_str() {
            "will-change" | "none" | "all" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default" => {
                return (false, false);
            }
            "filter" | "-webkit-filter" | "opacity" | "mask" | "mask-image" | "mask-border" | "-webkit-mask"
            | "-webkit-mask-image" | "clip-path" | "-webkit-clip-path" | "backdrop-filter"
            | "-webkit-backdrop-filter" | "mix-blend-mode" => {
                stacking = true;
                root = true;
            }
            "transform" | "translate" | "rotate" | "scale" | "perspective" | "isolation" | "position" | "contain" | "container-type" | "offset-path" | "view-transition-name" => {
                stacking = true;
            }
            _ => {}
        }
    }
    (stacking, root)
}

/// CSS text for a numeric value, for re-parsing after `var()` substitution.
fn value_to_css(v: &PropertyValue) -> Option<String> {
    // `inf` is not CSS: an infinite value is written back as `calc(infinity * 1unit)`.
    let dim = |n: f32, unit: &str| -> String {
        if n.is_nan() {
            format!("0{unit}")
        } else if n.is_infinite() {
            let sign = if n < 0.0 { "-" } else { "" };
            if unit.is_empty() { format!("calc({sign}infinity)") } else { format!("calc({sign}infinity * 1{unit})") }
        } else {
            format!("{n}{unit}")
        }
    };
    Some(match v {
        PropertyValue::Number(n) => dim(*n, ""),
        PropertyValue::Px(n) => dim(*n, "px"),
        PropertyValue::Percent(n) => dim(*n, "%"),
        PropertyValue::Em(n) => dim(*n, "em"),
        PropertyValue::Rem(n) => dim(*n, "rem"),
        PropertyValue::Lh(n) => dim(*n, "lh"),
        PropertyValue::FontRel(n, unit) => dim(*n, unit.as_str()),
        PropertyValue::Pt(n) => dim(*n, "pt"),
        PropertyValue::Vw(n) => dim(*n, "vw"),
        PropertyValue::Vh(n) => dim(*n, "vh"),
        PropertyValue::Calc(node) => node.to_css(),
        PropertyValue::Keyword(k) => k.clone(),
        PropertyValue::FontFamily(list) => list.join(", "),
        PropertyValue::Color(c) => format!(
            "rgba({}, {}, {}, {})",
            c.r,
            c.g,
            c.b,
            (c.a as f32 / 255.0 * 1000.0).round() / 1000.0
        ),
        _ => return None,
    })
}

fn apply_decl_with_vars(
    computed: &mut ComputedValues,
    decl: &Declaration,
    parent_font_size: f32,
    parent_style: Option<&ComputedValues>,
    local_vars: &HashMap<String, PropertyValue>,
    root_vars: &VarScope,
    allow_var_bg: bool,
) -> bool {
    apply_decl_with_vars_inner(
        computed,
        decl,
        parent_font_size,
        parent_style,
        local_vars,
        root_vars,
        allow_var_bg,
        0,
    )
}

thread_local! {
    /// Declarations parsed from text that `var()` substitution (or a `currentColor` swap)
    /// produced. Pages reuse a few custom properties on thousands of elements, so the same
    /// text comes back again and again; parsing it once per thread saves most of that work.
    static SUBSTITUTED_DECLS: std::cell::RefCell<HashMap<Box<str>, std::rc::Rc<[Declaration]>>> =
        std::cell::RefCell::new(HashMap::new());
}

/// Most texts a thread keeps parsed in [`SUBSTITUTED_DECLS`] before it starts over.
const SUBSTITUTED_DECLS_CAP: usize = 4096;

/// `nirvana_css::parse_inline_declarations(css)`, served from a per-thread cache.
fn parse_substituted_declarations(css: &str) -> std::rc::Rc<[Declaration]> {
    SUBSTITUTED_DECLS.with(|cache| {
        if let Some(hit) = cache.borrow().get(css) {
            return hit.clone();
        }
        let parsed: std::rc::Rc<[Declaration]> = nirvana_css::parse_inline_declarations(css).into();
        let mut cache = cache.borrow_mut();
        if cache.len() >= SUBSTITUTED_DECLS_CAP {
            cache.clear();
        }
        cache.insert(css.into(), parsed.clone());
        parsed
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_decl_with_vars_inner(
    computed: &mut ComputedValues,
    decl: &Declaration,
    parent_font_size: f32,
    parent_style: Option<&ComputedValues>,
    local_vars: &HashMap<String, PropertyValue>,
    root_vars: &VarScope,
    allow_var_bg: bool,
    depth: u8,
) -> bool {
    if decl.name.starts_with("--") || depth >= 8 {
        return false;
    }
    // CSS Color 5: resolve `light-dark(<light>, <dark>)` against inherited `color-scheme`,
    // then recurse so inner `var(--...)` arguments resolve too.
    if let PropertyValue::LightDark(ref light, ref dark) = decl.value {
        let picked = if computed.color_scheme_dark {
            dark.as_ref().clone()
        } else {
            light.as_ref().clone()
        };
        let resolved_decl = Declaration {
            name: decl.name.clone(),
            value: picked,
            important: decl.important,
        };
        return apply_decl_with_vars_inner(
            computed,
            &resolved_decl,
            parent_font_size,
            parent_style,
            local_vars,
            root_vars,
            allow_var_bg,
            depth + 1,
        );
    }
    if let PropertyValue::Keyword(ref k) = decl.value
        && !k.contains("var(")
        && let Some(text) = substitute_current_color_in_mix(
            k,
            if decl.name == "color" {
                parent_style.map(|p| p.color).unwrap_or(Rgba::new(0, 0, 0, 255))
            } else {
                computed.color
            },
        )
    {
        let css = format!("{}: {}", decl.name, text);
        let mut any = false;
        for d in parse_substituted_declarations(&css).iter() {
            let d = Declaration { important: decl.important, ..d.clone() };
            any |= apply_decl_with_vars_inner(
                computed,
                &d,
                parent_font_size,
                parent_style,
                local_vars,
                root_vars,
                allow_var_bg,
                depth + 1,
            );
        }
        return any;
    }
    if let PropertyValue::Keyword(ref k) = decl.value
        && k.contains("var(")
    {
        let low = k.trim();
        if decl.name == "transform" && low.contains("var(--tw-translate-x")
            && let Some(val) = local_vars
                .get("--tw-translate-x")
                .or_else(|| root_vars.get("--tw-translate-x"))
                .and_then(|v| resolve_var_value("left", v, local_vars, root_vars))
                && let PropertyValue::Percent(pct) = val
                && (pct <= -95.0 || pct >= 95.0)
            {
                computed.offscreen_hidden = true;
                return false;
            }
        if is_single_var_call(low) {
            if !allow_var_bg && decl.name == "background-color" {
                return false;
            }
            let Some(resolved) = resolve_var_value(&decl.name, &decl.value, local_vars, root_vars) else {
                return false;
            };
            let target_name = if decl.name == "background-color"
                && matches!(resolved, PropertyValue::Gradient(_) | PropertyValue::ImageUrl(_))
            {
                "background-image".to_string()
            } else {
                decl.name.clone()
            };
            if matches!(resolved, PropertyValue::LightDark(_, _))
                || matches!(&resolved, PropertyValue::Keyword(s) if s.contains("var("))
            {
                let next = Declaration {
                    name: target_name,
                    value: resolved,
                    important: decl.important,
                };
                return apply_decl_with_vars_inner(
                    computed,
                    &next,
                    parent_font_size,
                    parent_style,
                    local_vars,
                    root_vars,
                    allow_var_bg,
                    depth + 1,
                );
            }
            // A shorthand the parser splits (`margin`, `padding`, `font`) whose variable
            // held one parsed value is parsed again as text, so it reaches the longhands.
            let resolved = if matches!(target_name.as_str(), "margin" | "padding" | "font")
                && !matches!(resolved, PropertyValue::Keyword(_))
                && let Some(css) = value_to_css(&resolved)
            {
                PropertyValue::Keyword(css)
            } else {
                resolved
            };
            if let PropertyValue::Keyword(ref rk) = resolved
                && decl.name != "content"
            {
                let parsed = parse_substituted_declarations(&format!("{}: {rk}", target_name));
                if !parsed.is_empty() {
                    let mut dirty = false;
                    for d in parsed.iter() {
                        let d = Declaration { important: decl.important, ..d.clone() };
                        let unchanged = matches!(&d.value, PropertyValue::Keyword(s) if s == rk);
                        if unchanged {
                            dirty |= apply_declaration(computed, &d, parent_font_size, parent_style);
                        } else {
                            dirty |= apply_decl_with_vars_inner(
                                computed,
                                &d,
                                parent_font_size,
                                parent_style,
                                local_vars,
                                root_vars,
                                allow_var_bg,
                                depth + 1,
                            );
                        }
                    }
                    return dirty;
                }
            }
            let resolved_decl = Declaration {
                name: target_name,
                value: resolved,
                important: decl.important,
            };
            return apply_declaration(computed, &resolved_decl, parent_font_size, parent_style);
        }

        // Compound value containing `var(...)` (`calc(...)`, `rgba(...)`, `box-shadow`, `border`, etc.)
        let Some(text) = expand_vars_to_css(&decl.name, low, local_vars, root_vars, depth + 1) else {
            return false;
        };
        let parsed = parse_substituted_declarations(&format!("{}: {text}", decl.name));
        let mut dirty = false;
        for d in parsed.iter() {
            let d = Declaration { important: decl.important, ..d.clone() };
            dirty |= apply_declaration(computed, &d, parent_font_size, parent_style);
        }
        return dirty;
    }
    apply_declaration(computed, decl, parent_font_size, parent_style)
}


/// Every property `apply_css_wide_keyword` knows, but `direction` (and `unicode-bidi`),
/// which `all` leaves alone (CSS Cascade 4 §3.2), and the vendor aliases of others.
const ALL_SHORTHAND_PROPERTIES: &[&str] = &[
    "touch-action", "overflow-anchor", "display", "grid-template-columns", "grid-template-rows", "grid-auto-columns", "grid-auto-rows",
    "grid-template-areas", "grid-column", "grid-row", "position", "color", "background-color",
    "background-clip", "background-image", "background-size", "background-position",
    "background-repeat", "background-origin", "mask-image", "mask", "mask-size", "mask-position",
    "mask-repeat", "mask-origin", "mask-clip", "mask-mode", "mask-composite", "box-sizing",
    "box-shadow", "text-shadow", "width", "height", "min-width", "max-width", "min-height",
    "max-height", "margin-top", "margin-right", "margin-bottom", "margin-left", "padding-top",
    "padding-right", "padding-bottom", "padding-left", "top", "right", "bottom", "left", "border",
    "border-width", "border-top-width", "border-right-width", "border-bottom-width",
    "border-left-width", "border-color", "border-top-color", "border-right-color",
    "border-bottom-color", "border-left-color", "border-style", "border-top-style",
    "border-right-style", "border-bottom-style", "border-left-style", "outline-width",
    "outline-style", "accent-color", "caret-color", "outline-color", "outline-offset", "font-size",
    "font-weight", "font-style", "font-family", "letter-spacing", "border-spacing",
    "-nirvana-border-spacing-h", "-nirvana-border-spacing-v", "border-collapse", "table-layout",
    "word-spacing", "line-height", "white-space", "text-transform", "text-decoration",
    "text-decoration-line", "text-align", "text-indent", "text-overflow", "line-clamp",
    "box-orient", "overflow-wrap", "word-wrap", "word-break", "vertical-align", "baseline-shift",
    "object-fit", "object-position", "float", "clear", "opacity", "z-index", "visibility",
    "pointer-events", "overflow", "overflow-x", "overflow-y", "contain", "content-visibility",
    "contain-intrinsic-size", "appearance", "transform", "transform-origin", "transform-box",
    "translate", "rotate", "scale", "mix-blend-mode", "list-style", "list-style-type",
    "list-style-position", "list-style-image", "image-orientation", "counter-reset",
    "counter-increment", "counter-set", "quotes", "flex-grow", "flex-shrink", "flex-basis", "gap",
    "row-gap", "column-gap", "align-self", "justify-self", "place-self", "content",
    "-webkit-text-fill-color", "-webkit-line-clamp", "-webkit-box-orient",
];
fn apply_declaration(
    computed: &mut ComputedValues,
    decl: &Declaration,
    parent_font_size: f32,
    parent_style: Option<&ComputedValues>,
) -> bool {
    // CSS Logical 1: inline-start/end sides are left/right, or right/left when the
    // element's `direction` is rtl.
    if let Some(physical) = logical_inline_side(&decl.name, computed.direction) {
        let mapped = Declaration { name: physical.to_string(), value: decl.value.clone(), important: decl.important };
        return apply_declaration(computed, &mapped, parent_font_size, parent_style);
    }
    // Generic W3C CSS-wide keywords (`inherit`, `initial`, `unset`, `revert`)
    // (`animation-*` / `transition-*` handle them themselves, per list.)
    if let PropertyValue::Keyword(k) = &decl.value
        && !decl.name.starts_with("animation")
        && !decl.name.starts_with("transition")
        && !crate::scroll_timeline::is_timeline_property(&decl.name)
        && let Some(dirty) = apply_css_wide_keyword(computed, &decl.name, k, parent_style)
    {
        return dirty;
    }

    // CSS Color 5: resolve `light-dark(<light>, <dark>)` against inherited `color-scheme`.
    if let PropertyValue::LightDark(light, dark) = &decl.value {
        let picked = if computed.color_scheme_dark {
            dark.as_ref().clone()
        } else {
            light.as_ref().clone()
        };
        let resolved = Declaration {
            name: decl.name.clone(),
            value: picked,
            important: decl.important,
        };
        return apply_declaration(computed, &resolved, parent_font_size, parent_style);
    }

    if SVG_PRESENTATION_PROPS.contains(&decl.name.as_str())
        && let Some(text) = svg_decl_text(&decl.value)
    {
        computed.svg_decls.retain(|(k, _)| k != &decl.name);
        computed.svg_decls.push((decl.name.clone(), text));
    }

    let elem_fs = computed.font_size;
    let mut font_dirty = false;
    match decl.name.as_str() {
        "all" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                if matches!(low.as_str(), "unset" | "initial" | "revert") {
                    computed.background_color = Rgba::new(0, 0, 0, 0);
                    computed.background_image = None;
                    computed.background_image_url = None;
                    computed.bg = None;
                    computed.border_width = 0.0;
                    computed.border_top_width = 0.0;
                    computed.border_right_width = 0.0;
                    computed.border_bottom_width = 0.0;
                    computed.border_left_width = 0.0;
                    computed.border_colors = [None; 4];
                    computed.border_styles = [BorderStyle::None; 4];
                    computed.border_spec_widths = [BORDER_MEDIUM_PX; 4];
                    computed.border_radius = 0.0;
                    computed.border_radius_pct = 0.0;
                    computed.corner_radii = Default::default();
                    computed.padding_top = Length::Px(0.0);
                    computed.padding_right = Length::Px(0.0);
                    computed.padding_bottom = Length::Px(0.0);
                    computed.padding_left = Length::Px(0.0);
                    computed.margin_top = Length::Px(0.0);
                    computed.margin_right = Length::Px(0.0);
                    computed.margin_bottom = Length::Px(0.0);
                    computed.margin_left = Length::Px(0.0);
                    computed.box_shadow = None;
                    computed.box_shadows = None;
                    computed.text_decoration_underline = false;
                    if low == "unset" {
                        if let Some(p) = parent_style {
                            computed.color = p.color;
                            computed.font_size = p.font_size;
                            computed.font_weight = p.font_weight;
                            computed.font_style_italic = p.font_style_italic;
                            computed.text_align = p.text_align;
                        }
                    } else if low == "initial" {
                        computed.color = Rgba::new(0, 0, 0, 255);
                        computed.font_size = ROOT_FONT_SIZE_PX;
                        computed.font_weight = 400;
                        computed.font_style_italic = false;
                        computed.text_align = TextAlign::Left;
                    }
                    // Then every other property the CSS-wide keyword table knows (outline,
                    // caret and accent colours, display, sizes...), as `all` covers them all.
                    for name in ALL_SHORTHAND_PROPERTIES {
                        let _ = apply_css_wide_keyword(computed, name, &low, parent_style);
                    }
                    font_dirty = true;
                }
            }
        }
        "display" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let lk = k.to_ascii_lowercase();
                if lk != "none" && lk != "contents" {
                    computed.inline_table = lk == "inline-table";
                    computed.table_group = match lk.as_str() {
                        "table-header-group" => 1,
                        "table-footer-group" => 2,
                        "table-caption" => 3,
                        "table-column" => 4,
                        "table-column-group" => 5,
                        _ => 0,
                    };
                }
                let known = matches!(
                    lk.as_str(),
                    "inline-table" | "flow-root" | "block" | "list-item" | "inline" | "inline-block"
                        | "inline-flex" | "flex" | "grid" | "inline-grid" | "table" | "table-row-group"
                        | "table-header-group" | "table-footer-group" | "table-row" | "table-cell"
                        | "contents" | "none" | "-webkit-box" | "-webkit-inline-box" | "table-caption"
                        | "table-column" | "table-column-group"
                );
                if known {
                    computed.webkit_box = 0;
                }
                match lk.as_str() {
                    // The legacy WebKit box: a flex row, or (with `-webkit-box-orient:
                    // vertical`, settled once all declarations are in) a block of lines.
                    "-webkit-box" => {
                        computed.display = Display::Flex;
                        computed.is_grid = false;
                        computed.flow_root = false;
                        computed.webkit_box = 1;
                    }
                    "-webkit-inline-box" => {
                        computed.display = Display::InlineFlex;
                        computed.is_grid = false;
                        computed.webkit_box = 2;
                    }
                    "inline-table" => {
                        computed.display = Display::InlineBlock;
                        computed.is_grid = false;
                    }
                    "flow-root" => {
                        computed.display = Display::Block;
                        computed.is_grid = false;
                        computed.flow_root = true;
                    }
                    "block" | "list-item" => {
                        computed.flow_root = false;
                        computed.display = if k.eq_ignore_ascii_case("list-item") {
                            Display::ListItem
                        } else {
                            Display::Block
                        };
                        computed.is_grid = false;
                    }
                    "inline" => {
                        computed.display = Display::Inline;
                        computed.is_grid = false;
                    }
                    "inline-block" => {
                        computed.display = Display::InlineBlock;
                        computed.is_grid = false;
                    }
                    "inline-flex" => {
                        computed.display = Display::InlineFlex;
                        computed.is_grid = false;
                    }
                    "flex" => {
                        computed.display = Display::Flex;
                        computed.is_grid = false;
                    }
                    "grid" => {
                        computed.display = Display::Grid;
                        computed.is_grid = true;
                    }
                    "inline-grid" => {
                        computed.display = Display::InlineGrid;
                        computed.is_grid = true;
                    }
                    "table" => {
                        computed.display = Display::Table;
                        computed.is_grid = false;
                    }
                    "table-row-group" | "table-header-group" | "table-footer-group" => {
                        computed.display = Display::TableRowGroup;
                        computed.is_grid = false;
                    }
                    "table-row" => {
                        computed.display = Display::TableRow;
                        computed.is_grid = false;
                    }
                    "table-cell" => {
                        computed.display = Display::TableCell;
                        computed.is_grid = false;
                    }
                    // A caption is a block box of the table (its own formatting context).
                    "table-caption" => {
                        computed.display = Display::Block;
                        computed.is_grid = false;
                        computed.flow_root = true;
                    }
                    // Columns and column groups make no box of their own (their widths are
                    // read from the `<col>` elements, CSS 2.1 §17.3) unless positioning or
                    // floating blockifies them; the layout tree leaves them out. They are
                    // not `display: none`: counters on them still count.
                    "table-column" | "table-column-group" => {
                        computed.display = Display::Block;
                        computed.is_grid = false;
                    }
                    "contents" => {
                        computed.display = Display::Contents;
                        computed.is_grid = false;
                    }
                    "none" => computed.display = Display::None,
                    _ => {}
                }
            }
        }
        "position" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "static" => computed.position = Position::Static,
                    "relative" => computed.position = Position::Relative,
                    "absolute" => computed.position = Position::Absolute,
                    "fixed" => computed.position = Position::Fixed,
                    "sticky" => computed.position = Position::Sticky,
                    _ => {}
                }
            }
        }
        "translate" | "rotate" | "scale" => {
            let text = match &decl.value {
                PropertyValue::Keyword(k) => Some(k.to_ascii_lowercase()),
                PropertyValue::Px(p) => Some(format!("{p}px")),
                PropertyValue::Percent(p) => Some(format!("{p}%")),
                PropertyValue::Number(n) => Some(format!("{n}")),
                _ => None,
            };
            if let Some(low) = text {
                let len = |t: &str| parse_css_len_str(t, elem_fs);
                let parsed = match decl.name.as_str() {
                    "translate" => crate::effects::parse_translate_prop(&low, &len),
                    "rotate" => crate::effects::parse_rotate_prop(&low),
                    _ => crate::effects::parse_scale_prop(&low),
                };
                if let Some(ops) = parsed {
                    match decl.name.as_str() {
                        "translate" => {
                            // A whole box-width slide (`translate: -100%`) is how drawers hide;
                            // only a `position: fixed` one is left out (see `transform_offscreen`).
                            computed.transform_offscreen = low.starts_with("-100%")
                                || low.starts_with("100%")
                                || low.starts_with("-100vw")
                                || low.starts_with("100vw");
                            computed.indiv_translate = ops;
                        }
                        "rotate" => computed.indiv_rotate = ops,
                        _ => computed.indiv_scale = ops,
                    }
                }
            }
        }
        "animation" | "animation-name" | "animation-duration" | "animation-delay"
        | "animation-timing-function" | "animation-iteration-count" | "animation-direction"
        | "animation-fill-mode" | "animation-play-state" | "animation-timeline" | "animation-range"
        | "animation-range-start" | "animation-range-end" => {
            crate::animation::apply_animation_decl(computed, parent_style, &decl.name, &crate::animation::decl_text(decl));
        }
        "scroll-timeline" | "scroll-timeline-name" | "scroll-timeline-axis" | "view-timeline"
        | "view-timeline-name" | "view-timeline-axis" | "view-timeline-inset" | "timeline-scope" => {
            crate::scroll_timeline::apply_timeline_decl(computed, parent_style, &decl.name, &crate::animation::decl_text(decl));
        }
        "transition" | "transition-property" | "transition-duration" | "transition-delay"
        | "transition-timing-function" => {
            crate::animation::apply_transition_decl(computed, parent_style, &decl.name, &crate::animation::decl_text(decl));
        }
        "transform" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                computed.transform_offscreen = false;
                if low == "none" {
                    computed.offscreen_hidden = false;
                    computed.transform = Transform2d::default();
                    computed.transform_ops.clear();
                } else {
                    // Off-canvas drawers (`position: fixed` slid out by a whole width) are
                    // left out once the cascade is done; everything else is drawn moved
                    // (`left: 100%; transform: translateX(-100%)` right-aligns a tooltip).
                    computed.transform_offscreen = low.contains("-100%")
                        || low.contains("-999")
                        || low.contains("-100vw")
                        || low.contains("translatex(100%")
                        || low.contains("translatex(100vw")
                        || low.contains("translate3d(100%")
                        || low.contains("translate(100%");
                    let len = |t: &str| parse_css_len_str(t, elem_fs);
                    let ops = crate::effects::parse_transform(&low, &len);
                    if !ops.is_empty() && ops.iter().all(|o| o.is_translate()) && !low.contains('%') {
                        // Pure px translations keep the cheap translate path.
                        computed.transform = parse_transform_2d(&low, elem_fs);
                        computed.transform_ops.clear();
                    } else if !ops.is_empty() {
                        computed.transform = Transform2d::default();
                        computed.transform_ops = ops;
                    } else {
                        computed.transform = parse_transform_2d(&low, elem_fs);
                    }
                }
            } else if let PropertyValue::Percent(pct) = decl.value
                && pct <= -95.0
            {
                computed.offscreen_hidden = true;
            } else if let PropertyValue::Px(px) = decl.value
                && px <= -500.0
            {
                computed.offscreen_hidden = true;
            }
        }
        "filter" | "-webkit-filter" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                // Function names are matched case-insensitively; a `url(#id)` keeps its case.
                let len = |t: &str| parse_css_len_str(t, elem_fs);
                let ops = crate::effects::parse_filter(k, &len, &parse_color_text);
                computed.blur_radius = 0.0;
                computed.filters = ops;
            }
        }
        "transform-origin" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let len = |t: &str| parse_css_len_str(t, elem_fs);
                computed.transform_origin = crate::effects::parse_origin(&k.to_ascii_lowercase(), &len);
                computed.transform_origin_set = true;
            }
        }
        "transform-box" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.transform_box = match k.to_ascii_lowercase().trim() {
                    "content-box" => 1,
                    "border-box" => 2,
                    "fill-box" => 3,
                    "stroke-box" => 4,
                    "view-box" => 5,
                    _ => computed.transform_box,
                };
            }
        }
        "perspective" => match &decl.value {
            PropertyValue::Px(p) => computed.perspective = p.max(0.0),
            PropertyValue::Keyword(k) => {
                computed.perspective = parse_css_len_str(&k.to_ascii_lowercase(), elem_fs).unwrap_or(0.0).max(0.0)
            }
            _ => {}
        },
        "backface-visibility" | "-webkit-backface-visibility" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.backface_hidden = k.eq_ignore_ascii_case("hidden");
            }
        }
        "will-change" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let (stacking, root) = crate::compute::will_change_flags(k);
                computed.will_change_stacking = stacking;
                computed.will_change_backdrop_root = root;
            }
        }
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.backdrop_blur_radius = parse_blur_px(&k.to_ascii_lowercase(), elem_fs);
                let len = |t: &str| parse_css_len_str(t, elem_fs);
                computed.backdrop_filters = crate::effects::parse_filter(k, &len, &parse_color_text);
            }
        }
        "background-size" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                let len = |t: &str| parse_css_len_str(t, elem_fs);
                if let Some(list) = crate::background::parse_list(&low, |e| crate::background::parse_size(e, &len)) {
                    computed.bg_mut().sizes = list;
                }
            }
        }
        "background-position" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                // An invalid entry anywhere drops the whole declaration, as in browsers.
                if let Some(list) = crate::background::parse_list(&low, |p| parse_bg_position(p, elem_fs))
                    && !list.is_empty()
                {
                    computed.bg_mut().positions = list;
                }
            }
        }
        "background-repeat" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                if let Some(list) = crate::background::parse_list(&low, crate::background::parse_repeat) {
                    computed.bg_mut().repeats = list;
                }
            }
        }
        "background-attachment" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && let Some(list) = crate::background::parse_list(k, crate::background::parse_attachment)
            {
                computed.bg_mut().attachments = list;
            }
        }
        "background-origin" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && let Some(list) = crate::background::parse_list(k, crate::background::parse_box)
            {
                computed.bg_mut().origins = list;
            }
        }
        "mask-size" | "-webkit-mask-size" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                let len = |t: &str| parse_css_len_str(t, elem_fs);
                if let Some(list) = crate::background::parse_list(&low, |e| crate::background::parse_size(e, &len)) {
                    computed.mask_mut().lists.sizes = list;
                }
            }
        }
        "mask-position" | "-webkit-mask-position" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                if let Some(list) = crate::background::parse_list(&low, |p| parse_bg_position(p, elem_fs)) {
                    computed.mask_mut().lists.positions = list;
                }
            }
        }
        "mask-repeat" | "-webkit-mask-repeat" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                if let Some(list) = crate::background::parse_list(&low, crate::background::parse_repeat) {
                    computed.mask_mut().lists.repeats = list;
                }
            }
        }
        "mask-origin" | "-webkit-mask-origin" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && let Some(list) = crate::background::parse_list(k, |e| crate::background::parse_mask_box(e, false))
            {
                computed.mask_mut().lists.origins = list.into_iter().map(|(b, _)| b).collect();
            }
        }
        "mask-clip" | "-webkit-mask-clip" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && let Some(list) = crate::background::parse_list(k, |e| crate::background::parse_mask_box(e, true))
            {
                let m = computed.mask_mut();
                m.no_clips = list.iter().map(|&(_, n)| n).collect();
                m.lists.clips = list.into_iter().map(|(b, _)| b).collect();
            }
        }
        "mask-mode" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && let Some(list) = crate::background::parse_list(k, crate::background::parse_mask_mode)
            {
                computed.mask_mut().modes = list;
            }
        }
        "mask-composite" | "-webkit-mask-composite" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && let Some(list) = crate::background::parse_list(k, crate::background::parse_mask_composite)
            {
                computed.mask_mut().composites = list;
            }
        }
        "clip" | "clip-path" | "-webkit-clip-path" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                if decl.name != "clip" {
                    let len = |t: &str| parse_css_len_str(t, elem_fs);
                    computed.clip_path = crate::effects::parse_clip_path(&low, &len);
                }
                if low == "auto" || low == "none" {
                    computed.clip_path = None;
                    computed.offscreen_hidden = false;
                } else if low.contains("rect(0")
                    || low.contains("rect(1px")
                    || low.contains("inset(50%")
                    || low.contains("inset(100%")
                    || low.contains("polygon(0px 0px, 0px 0px")
                    || low.contains("polygon(0 0, 0 0")
                    || low.contains("circle(0")
                {
                    computed.offscreen_hidden = true;
                }
            }
        }
        "contain" => {
            let text = value_to_css(&decl.value).unwrap_or_default().to_ascii_lowercase();
            let has = |w: &str| text.split_ascii_whitespace().any(|t| t == w);
            computed.contain_paint = has("paint") || has("strict") || has("content");
            computed.contain_size = has("size") || has("strict");
            computed.contain_inline_size = has("inline-size");
            computed.contain_style = has("style") || has("strict") || has("content");
            computed.contain_layout = has("layout") || has("strict") || has("content");
        }
        "contain-intrinsic-size" | "contain-intrinsic-width" | "contain-intrinsic-height"
        | "contain-intrinsic-inline-size" | "contain-intrinsic-block-size" => {
            let text = value_to_css(&decl.value).unwrap_or_default().to_ascii_lowercase();
            // `[auto]? <length> | none`, once per axis. `auto` (remember the last laid-out
            // size) falls back to the length.
            let lens: Vec<Option<f32>> = {
                let mut out = Vec::new();
                for w in text.split_ascii_whitespace() {
                    if w == "auto" {
                        continue;
                    }
                    out.push(if w == "none" { None } else { parse_css_len_str(w, elem_fs).filter(|v| *v >= 0.0) });
                }
                out
            };
            if let Some(first) = lens.first().copied() {
                match decl.name.as_str() {
                    "contain-intrinsic-width" | "contain-intrinsic-inline-size" => computed.contain_intrinsic_width = first,
                    "contain-intrinsic-height" | "contain-intrinsic-block-size" => computed.contain_intrinsic_height = first,
                    _ => {
                        computed.contain_intrinsic_width = first;
                        computed.contain_intrinsic_height = lens.get(1).copied().unwrap_or(first);
                    }
                }
            }
        }
        "content-visibility" => {
            let text = value_to_css(&decl.value).unwrap_or_default().to_ascii_lowercase();
            computed.content_visibility = match text.trim() {
                "auto" => ContentVisibility::Auto,
                "hidden" => ContentVisibility::Hidden,
                _ => ContentVisibility::Visible,
            };
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let kw = match &decl.value {
                PropertyValue::Keyword(k) => Some(k.as_str()),
                PropertyValue::Auto => Some("auto"),
                _ => None,
            };
            computed.overflow_visible_declared =
                kw.is_some_and(|k| k.split_whitespace().all(|t| t.eq_ignore_ascii_case("visible")));
            if let Some(k) = kw {
                let low = k.to_ascii_lowercase();
                // `overflow: <x> <y>`; one value sets both. A visible axis next to a
                // scrolling one computes to auto (CSS Overflow 3 §3.1).
                let parts: Vec<Option<crate::values::Overflow>> =
                    low.split_whitespace().map(crate::values::Overflow::parse).collect();
                let axes = match (decl.name.as_str(), parts.as_slice()) {
                    ("overflow", [Some(a)]) => Some((Some(*a), Some(*a))),
                    ("overflow", [Some(a), Some(b)]) => Some((Some(*a), Some(*b))),
                    ("overflow-x", [Some(a)]) => Some((Some(*a), None)),
                    ("overflow-y", [Some(a)]) => Some((None, Some(*a))),
                    _ => None,
                };
                if let Some((x, y)) = axes {
                    if let Some(x) = x {
                        computed.overflow_x = x;
                    }
                    if let Some(y) = y {
                        computed.overflow_y = y;
                    }
                }
                let low = low.split_whitespace().next().unwrap_or("").to_string();
                let is_clip = matches!(low.as_str(), "hidden" | "clip" | "auto" | "scroll" | "overlay");
                if decl.name == "overflow" {
                    computed.overflow_hidden = is_clip;
                    computed.overflow_x_scroll = matches!(low.as_str(), "auto" | "scroll" | "overlay");
                } else {
                    if is_clip {
                        computed.overflow_hidden = true;
                    }
                    if decl.name == "overflow-x" {
                        computed.overflow_x_scroll = matches!(low.as_str(), "auto" | "scroll" | "overlay");
                    }
                }
            }
        }
        "left" | "top" | "right" | "bottom" | "margin-left" => {
            match decl.name.as_str() {
                "margin-left" => apply_length(&mut computed.margin_left, &decl.value, elem_fs),
                "left" => apply_length(&mut computed.left, &decl.value, elem_fs),
                "top" => apply_length(&mut computed.top, &decl.value, elem_fs),
                "right" => apply_length(&mut computed.right, &decl.value, elem_fs),
                "bottom" => apply_length(&mut computed.bottom, &decl.value, elem_fs),
                _ => {}
            }
        }
        "z-index" => match &decl.value {
            v if unitless_number(v).is_some() => {
                if let Some(n) = unitless_number(v) {
                    computed.z_index = Some(n.round() as i32);
                }
            }
            PropertyValue::Auto => {
                computed.z_index = None;
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => {
                computed.z_index = None;
            }
            _ => {}
        },
        "isolation" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.isolation_isolate = k.eq_ignore_ascii_case("isolate");
            }
        }
        "fill" | "stroke" | "stop-color" => {
            let paint = match &decl.value {
                PropertyValue::Color(c) => Some(format!("rgba({},{},{},{})", c.r, c.g, c.b, c.a as f32 / 255.0)),
                PropertyValue::ImageUrl(u) => Some(format!("url({u})")),
                PropertyValue::Keyword(k) if !k.contains("var(") => {
                    let low = k.trim().to_ascii_lowercase();
                    match low.as_str() {
                        "inherit" | "unset" | "initial" | "revert" | "context-fill" | "context-stroke" => None,
                        _ => Some(k.trim().to_string()),
                    }
                }
                _ => None,
            };
            if let Some(p) = paint {
                match decl.name.as_str() {
                    "fill" => computed.svg_fill = Some(p),
                    "stroke" => computed.svg_stroke = Some(p),
                    _ => computed.svg_stop_color = Some(p),
                }
            }
        }
        "color" => match &decl.value {
            PropertyValue::Color(c) => computed.color = *c,
            PropertyValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
                // Per CSS Color 4 §4.4, `currentColor` on the `color` property
                // resolves to the inherited parent color (not the UA default).
                "inherit" | "unset" | "currentcolor" => {
                    computed.color = parent_style.map(|p| p.color).unwrap_or(Rgba::new(0, 0, 0, 255));
                }
                // CSS Color 4 system colour: the UA's `html { color: CanvasText }` is
                // black in the light scheme and white in the dark one.
                "initial" | "canvastext" | "fieldtext" | "buttontext" => {
                    computed.color = if computed.color_scheme_dark {
                        Rgba::new(255, 255, 255, 255)
                    } else {
                        Rgba::new(0, 0, 0, 255)
                    };
                }
                "linktext" => {
                    computed.color = if computed.color_scheme_dark {
                        Rgba::new(0x9e, 0x9e, 0xff, 255)
                    } else {
                        Rgba::new(0, 0, 0xee, 255)
                    };
                }
                _ => {}
            },
            _ => {}
        },
        "background-color" => match &decl.value {
            PropertyValue::Color(c) => computed.background_color = *c,
            PropertyValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
                "transparent" | "none" | "initial" | "unset" => {
                    computed.background_color = Rgba::new(0, 0, 0, 0);
                }
                "inherit" => {
                    computed.background_color = parent_style.map(|p| p.background_color).unwrap_or(Rgba::new(0, 0, 0, 0));
                }
                "currentcolor" => computed.background_color = computed.color,
                other => {
                    if let Some(c) = scheme_system_color(other, computed.color_scheme_dark) {
                        computed.background_color = c;
                    }
                }
            },
            _ => {}
        },
        "box-shadow" => match &decl.value {
            PropertyValue::BoxShadows(layers) => {
                let resolved: Option<Vec<BoxShadowLayer>> = layers
                    .iter()
                    .map(|l| {
                        Some(BoxShadowLayer {
                            offset_x: resolve_px(&l.offset_x, elem_fs)?,
                            offset_y: resolve_px(&l.offset_y, elem_fs)?,
                            blur: resolve_px(&l.blur, elem_fs)?.max(0.0),
                            spread: resolve_px(&l.spread, elem_fs)?,
                            color: l.color,
                            inset: l.inset,
                        })
                    })
                    .collect();
                if let Some(resolved) = resolved {
                    computed.box_shadow = resolved
                        .iter()
                        .find(|l| !l.inset)
                        .map(|l| (l.offset_x, l.offset_y, l.blur, l.color.unwrap_or(computed.color)));
                    computed.box_shadows = Some(resolved.into());
                }
            }
            PropertyValue::Shadow { x, y, blur, color } => {
                computed.box_shadow = Some((*x, *y, *blur, *color));
                computed.box_shadows = Some(
                    vec![BoxShadowLayer {
                        offset_x: *x,
                        offset_y: *y,
                        blur: *blur,
                        spread: 0.0,
                        color: Some(*color),
                        inset: false,
                    }]
                    .into(),
                );
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                computed.box_shadow = None;
                computed.box_shadows = None;
            }
            PropertyValue::Keyword(k) if !k.contains("var(") => {
                // A value only known after var() substitution: parse it as a declaration.
                for d in nirvana_css::parse_inline_declarations(&format!("box-shadow: {k}")) {
                    if matches!(d.value, PropertyValue::BoxShadows(_)) {
                        apply_declaration(computed, &d, parent_font_size, parent_style);
                    }
                }
            }
            _ => {}
        },
        "color-scheme" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let mut has_dark = false;
                let mut has_light = false;
                for word in k.split_ascii_whitespace() {
                    if word.eq_ignore_ascii_case("dark") {
                        has_dark = true;
                    } else if word.eq_ignore_ascii_case("light") || word.eq_ignore_ascii_case("normal") {
                        has_light = true;
                    }
                }
                // `color-scheme: dark` forces dark; `light dark` follows the user's scheme.
                computed.color_scheme_dark = has_dark && (!has_light || nirvana_css::prefers_dark());
            }
        }
        "mask-image" | "-webkit-mask-image" | "mask" | "-webkit-mask" => {
            use crate::background::BgImage;
            let image_of = |v: &PropertyValue| match v {
                PropertyValue::Gradient(g) => {
                    let mut g = g.clone();
                    g.resolve_lh(ACTIVE_LH_PX.with(Cell::get));
                    g.resolve_lengths_in(
                        elem_fs,
                        rem_px(),
                        ACTIVE_VW_PX.with(Cell::get),
                        ACTIVE_VH_PX.with(Cell::get),
                        active_container_basis(),
                    );
                    Some(BgImage::Gradient(g))
                }
                PropertyValue::ImageUrl(u) => Some(BgImage::Url(u.clone())),
                PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => Some(BgImage::None),
                _ => None,
            };
            let images: Option<Vec<BgImage>> = match &decl.value {
                PropertyValue::ImageLayers(layers) => layers.iter().map(|l| image_of(l).or(Some(BgImage::None))).collect(),
                other => image_of(other).map(|i| vec![i]),
            };
            if let Some(images) = images {
                computed.mask_image_url = images.iter().find_map(|i| match i {
                    BgImage::Url(u) => Some(u.clone()),
                    _ => None,
                });
                computed.mask_mut().lists.images = images;
            }
        }
        "background-image" => match &decl.value {
            PropertyValue::ImageLayers(layers) => {
                use crate::background::BgImage;
                let mut images = Vec::with_capacity(layers.len());
                for layer in layers {
                    images.push(match layer {
                        PropertyValue::Gradient(g) => {
                            let mut g = g.clone();
                            g.resolve_lh(ACTIVE_LH_PX.with(Cell::get));
                            g.resolve_lengths_in(
                                elem_fs,
                                rem_px(),
                                ACTIVE_VW_PX.with(Cell::get),
                                ACTIVE_VH_PX.with(Cell::get),
                                active_container_basis(),
                            );
                            BgImage::Gradient(g)
                        }
                        PropertyValue::ImageUrl(u) => BgImage::Url(u.clone()),
                        _ => BgImage::None,
                    });
                }
                // The single-image fields keep the top visible layer for code that only
                // looks at one image (background-clip: text, image preloading).
                computed.background_image = images.iter().find_map(|i| match i {
                    BgImage::Gradient(g) if !g.is_fully_transparent() => Some(g.clone()),
                    _ => None,
                });
                computed.background_image_url = images.iter().find_map(|i| match i {
                    BgImage::Url(u) => Some(u.clone()),
                    _ => None,
                });
                computed.bg_mut().images = images;
            }
            PropertyValue::Gradient(gradient) => {
                if let Some(bg) = computed.bg.as_mut() {
                    std::sync::Arc::make_mut(bg).images.clear();
                }
                let mut gradient = gradient.clone();
                gradient.resolve_lh(ACTIVE_LH_PX.with(Cell::get));
                gradient.resolve_lengths_in(
                    elem_fs,
                    rem_px(),
                    ACTIVE_VW_PX.with(Cell::get),
                    ACTIVE_VH_PX.with(Cell::get),
                    active_container_basis(),
                );
                computed.background_image = Some(gradient);
                computed.background_image_url = None;
            }
            PropertyValue::ImageUrl(url) => {
                if let Some(bg) = computed.bg.as_mut() {
                    std::sync::Arc::make_mut(bg).images.clear();
                }
                computed.background_image_url = Some(url.clone());
                computed.background_image = None;
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                if let Some(bg) = computed.bg.as_mut() {
                    std::sync::Arc::make_mut(bg).images.clear();
                }
                computed.background_image = None;
                computed.background_image_url = None;
            }
            _ => {}
        },
        "background-clip" | "-webkit-background-clip" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.background_clip_text = k.split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("text"));
                // `text` clips to the glyphs; for box painting it reads as border-box.
                let entry = |e: &str| {
                    if e.trim().eq_ignore_ascii_case("text") {
                        Some(crate::background::BoxArea::BorderBox)
                    } else {
                        crate::background::parse_box(e)
                    }
                };
                if let Some(list) = crate::background::parse_list(k, entry) {
                    computed.bg_mut().clips = list;
                }
            }
        }
        "-webkit-text-fill-color" => match &decl.value {
            PropertyValue::Color(c) => computed.text_fill_color = Some(*c),
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") => {
                computed.text_fill_color = None;
            }
            _ => {}
        },
        "border-color" | "border-top-color" | "border-right-color" | "border-bottom-color"
        | "border-left-color" => {
            let color = match &decl.value {
                PropertyValue::Color(c) => Some(Some(*c)),
                PropertyValue::Keyword(k)
                    if matches!(
                        k.trim().to_ascii_lowercase().as_str(),
                        "currentcolor" | "initial" | "unset" | "revert"
                    ) =>
                {
                    Some(None)
                }
                PropertyValue::Keyword(k) => {
                    scheme_system_color(&k.trim().to_ascii_lowercase(), computed.color_scheme_dark).map(Some)
                }
                _ => None,
            };
            if let Some(c) = color {
                for &i in border_sides(&decl.name) {
                    computed.border_colors[i] = c;
                }
            }
        }
        "margin-top" => apply_length(&mut computed.margin_top, &decl.value, elem_fs),
        "margin-right" => apply_length(&mut computed.margin_right, &decl.value, elem_fs),
        "margin-bottom" => apply_length(&mut computed.margin_bottom, &decl.value, elem_fs),
        "padding-top" => apply_padding(&mut computed.padding_top, &decl.value, elem_fs),
        "padding-right" => apply_padding(&mut computed.padding_right, &decl.value, elem_fs),
        "padding-bottom" => apply_padding(&mut computed.padding_bottom, &decl.value, elem_fs),
        "padding-left" => apply_padding(&mut computed.padding_left, &decl.value, elem_fs),
        "border" | "border-width" | "border-top-width" | "border-right-width"
        | "border-bottom-width" | "border-left-width" => {
            let px = match &decl.value {
                PropertyValue::Keyword(k) => match k.trim().to_ascii_lowercase().as_str() {
                    "thin" => Some(1.0),
                    "medium" | "initial" | "unset" | "revert" => Some(BORDER_MEDIUM_PX),
                    "thick" => Some(5.0),
                    _ => resolve_px(&decl.value, elem_fs),
                },
                other => resolve_px(other, elem_fs),
            };
            if let Some(p) = px.filter(|p| p.is_finite()) {
                for &i in border_sides(&decl.name) {
                    computed.border_spec_widths[i] = p.max(0.0);
                }
            }
        }
        "border-style" | "border-top-style" | "border-right-style" | "border-bottom-style"
        | "border-left-style" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.trim().to_ascii_lowercase();
                let style = if matches!(low.as_str(), "initial" | "unset" | "revert") {
                    Some(BorderStyle::None)
                } else {
                    BorderStyle::parse(&low)
                };
                if let Some(st) = style {
                    for &i in border_sides(&decl.name) {
                        computed.border_styles[i] = st;
                    }
                }
            }
        }
        name if nirvana_css::parser::is_radius_property(name) => {
            apply_radius_decl(computed, name, &decl.value, elem_fs);
        }
        "aspect-ratio" => match decl.value {
            PropertyValue::Number(r) if r.is_finite() && r > 0.0 => computed.aspect_ratio = r.clamp(0.1, 10.0),
            PropertyValue::Keyword(ref k) if k.eq_ignore_ascii_case("auto") => computed.aspect_ratio = 0.0,
            _ => {}
        },
        "width" => {
            let fit = matches!(&decl.value, PropertyValue::Keyword(k)
                if matches!(k.to_ascii_lowercase().as_str(), "fit-content" | "max-content"));
            if fit {
                computed.min_width_fit_content = true;
            }
            computed.width_fit_content = fit;
            apply_length(&mut computed.width, &decl.value, elem_fs);
        }
        "height" => apply_length(&mut computed.height, &decl.value, elem_fs),
        "min-width" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && matches!(k.to_ascii_lowercase().as_str(), "fit-content" | "max-content")
            {
                computed.min_width_fit_content = true;
            }
            apply_length(&mut computed.min_width, &decl.value, elem_fs);
        }
        "max-width" => apply_length(&mut computed.max_width, &decl.value, elem_fs),
        "min-height" => {
            computed.min_height_content = matches!(&decl.value, PropertyValue::Keyword(k)
                if matches!(k.to_ascii_lowercase().as_str(), "min-content" | "max-content" | "fit-content"));
            apply_length(&mut computed.min_height, &decl.value, elem_fs);
        }
        "writing-mode" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let k = k.to_ascii_lowercase();
                computed.vertical_writing_mode = k.starts_with("vertical") || k.starts_with("sideways") || k == "tb" || k.starts_with("tb-");
            }
        }
        "max-height" => {
            computed.max_height_content = matches!(&decl.value, PropertyValue::Keyword(k)
                if matches!(k.to_ascii_lowercase().as_str(), "min-content" | "max-content" | "fit-content"));
            apply_length(&mut computed.max_height, &decl.value, elem_fs);
        }
        "text-indent" => apply_length(&mut computed.text_indent, &decl.value, elem_fs),
        "outline-width" => {
            if let Some(p) = resolve_px(&decl.value, elem_fs) {
                computed.outline_width = p.max(0.0);
            }
        }
        "outline-offset" => {
            if let PropertyValue::Keyword(k) = &decl.value
                && k.eq_ignore_ascii_case("inset")
            {
                computed.outline_offset_inset = true;
                computed.outline_offset = 0.0;
            } else if let Some(p) = resolve_px(&decl.value, elem_fs) {
                computed.outline_offset = p;
                computed.outline_offset_inset = false;
            }
        }
        "caret-color" => match &decl.value {
            PropertyValue::Color(c) => computed.caret_color = Some(*c),
            PropertyValue::Auto => computed.caret_color = None,
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => computed.caret_color = None,
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") => {
                computed.caret_color = Some(computed.color);
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("transparent") => {
                computed.caret_color = Some(Rgba::new(0, 0, 0, 0));
            }
            _ => {}
        },
        "accent-color" => match &decl.value {
            PropertyValue::Color(c) => computed.accent_color = Some(*c),
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => computed.accent_color = None,
            PropertyValue::Auto => computed.accent_color = None,
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") => {
                computed.accent_color = Some(computed.color);
            }
            _ => {}
        },
        "outline-color" => match &decl.value {
            PropertyValue::Color(c) => {
                computed.outline_color = Some(*c);
                computed.outline_color_auto = false;
            }
            PropertyValue::Auto => {
                computed.outline_color = None;
                computed.outline_color_auto = true;
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("auto") => {
                computed.outline_color = None;
                computed.outline_color_auto = true;
            }
            // `None` paints in the element's own (used) `color`.
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("currentcolor") || k.eq_ignore_ascii_case("invert") => {
                computed.outline_color = None;
                computed.outline_color_auto = false;
            }
            _ => {}
        },
        "outline-style" => {
            let auto = matches!(&decl.value, PropertyValue::Auto)
                || matches!(&decl.value, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("auto"));
            if auto {
                computed.outline_style = BorderStyle::Solid;
                computed.outline_auto = true;
            } else if let PropertyValue::Keyword(k) = &decl.value
                && let Some(st) = BorderStyle::parse(k)
            {
                computed.outline_style = st;
                computed.outline_auto = false;
            }
        }
        "text-shadow" => match &decl.value {
            PropertyValue::Shadow { x, y, blur, color } => {
                computed.text_shadow = Some((*x, *y, *blur, *color));
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                computed.text_shadow = None;
            }
            _ => {}
        },
        "vertical-align" => match &decl.value {
            PropertyValue::Keyword(k) => {
                computed.vertical_align = match k.to_ascii_lowercase().as_str() {
                    "top" => VerticalAlign::Top,
                    "middle" => VerticalAlign::Middle,
                    "bottom" => VerticalAlign::Bottom,
                    "text-top" => VerticalAlign::TextTop,
                    "text-bottom" => VerticalAlign::TextBottom,
                    "sub" => VerticalAlign::Sub,
                    "super" => VerticalAlign::Super,
                    "center" => VerticalAlign::Center,
                    _ => VerticalAlign::Baseline,
                };
            }
            PropertyValue::Percent(p) => {
                // A percentage of the element's own line height.
                let lh = if computed.line_height > 0.0 { computed.line_height } else { elem_fs * 1.2 };
                computed.vertical_align = VerticalAlign::Px(p / 100.0 * lh);
            }
            other => {
                if let Some(px) = resolve_px(other, elem_fs) {
                    computed.vertical_align = VerticalAlign::Px(px);
                }
            }
        },
        // CSS Inline 3: the shift part of `vertical-align`.
        "baseline-shift" => match &decl.value {
            PropertyValue::Keyword(k) => {
                computed.vertical_align = match k.to_ascii_lowercase().as_str() {
                    "top" => VerticalAlign::Top,
                    "center" => VerticalAlign::Center,
                    "bottom" => VerticalAlign::Bottom,
                    "sub" => VerticalAlign::Sub,
                    "super" => VerticalAlign::Super,
                    _ => VerticalAlign::Baseline,
                };
            }
            PropertyValue::Percent(p) => {
                let lh = if computed.line_height > 0.0 { computed.line_height } else { elem_fs * 1.2 };
                computed.vertical_align = VerticalAlign::Px(p / 100.0 * lh);
            }
            other => {
                if let Some(px) = resolve_px(other, elem_fs) {
                    computed.vertical_align = VerticalAlign::Px(px);
                }
            }
        },
        "clear" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.clear = match k.to_ascii_lowercase().as_str() {
                    "left" | "inline-start" => ClearMode::Left,
                    "right" | "inline-end" => ClearMode::Right,
                    "both" => ClearMode::Both,
                    _ => ClearMode::None,
                };
            }
        }
        "line-clamp" => {
            computed.line_clamp_auto = false;
            if let Some(n) = unitless_number(&decl.value) {
                computed.line_clamp = if n >= 1.0 { n.round().min(1000.0) as u32 } else { 0 };
            } else if let PropertyValue::Keyword(k) = &decl.value {
                // `line-clamp: none | auto | <integer> [block-ellipsis]`: the shorthand's
                // other parts (`continue`, `block-ellipsis`) only change how it is drawn.
                let mut lines = 0u32;
                let mut auto = false;
                for t in k.split_whitespace() {
                    if t.eq_ignore_ascii_case("auto") {
                        auto = true;
                    } else if let Ok(n) = t.parse::<f32>() {
                        lines = if n >= 1.0 { n.round().min(1000.0) as u32 } else { 0 };
                    }
                }
                computed.line_clamp = lines;
                computed.line_clamp_auto = auto && lines == 0;
            } else if matches!(decl.value, PropertyValue::Auto) {
                computed.line_clamp = 0;
                computed.line_clamp_auto = true;
            }
        }
        "-webkit-line-clamp" => {
            if let Some(n) = unitless_number(&decl.value) {
                computed.webkit_line_clamp = if n >= 1.0 { n.round().min(1000.0) as u32 } else { 0 };
            } else if matches!(&decl.value, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none")) {
                computed.webkit_line_clamp = 0;
            }
        }
        "-webkit-box-orient" | "box-orient" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.webkit_box_vertical =
                    k.eq_ignore_ascii_case("vertical") || k.eq_ignore_ascii_case("block-axis");
            }
        }
        "text-overflow" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.text_overflow = if k.eq_ignore_ascii_case("ellipsis") {
                    TextOverflow::Ellipsis
                } else {
                    TextOverflow::Clip
                };
            }
        }
        "overflow-wrap" | "word-wrap" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.overflow_wrap = match k.to_ascii_lowercase().as_str() {
                    "break-word" => OverflowWrap::BreakWord,
                    "anywhere" => OverflowWrap::Anywhere,
                    _ => OverflowWrap::Normal,
                };
            }
        }
        "word-break" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.word_break = match k.to_ascii_lowercase().as_str() {
                    "break-all" => WordBreak::BreakAll,
                    "keep-all" => WordBreak::KeepAll,
                    "break-word" => {
                        computed.overflow_wrap = OverflowWrap::BreakWord;
                        WordBreak::Normal
                    }
                    _ => WordBreak::Normal,
                };
            }
        }
        "object-position" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.object_position = parse_background_position(&k.to_ascii_lowercase(), elem_fs);
            }
        }
        "object-fit" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.object_fit = match k.to_ascii_lowercase().as_str() {
                    "contain" => ObjectFit::Contain,
                    "cover" => ObjectFit::Cover,
                    "none" => ObjectFit::None,
                    "scale-down" => ObjectFit::ScaleDown,
                    _ => ObjectFit::Fill,
                };
            }
        }
        "direction" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.direction = if k.eq_ignore_ascii_case("rtl") {
                    Direction::Rtl
                } else {
                    Direction::Ltr
                };
            }
        }
        "mix-blend-mode" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.mix_blend_mode = match k.to_ascii_lowercase().as_str() {
                    "multiply" => MixBlendMode::Multiply,
                    "screen" => MixBlendMode::Screen,
                    "overlay" => MixBlendMode::Overlay,
                    "darken" => MixBlendMode::Darken,
                    "lighten" => MixBlendMode::Lighten,
                    "difference" => MixBlendMode::Difference,
                    "exclusion" => MixBlendMode::Exclusion,
                    "color-dodge" => MixBlendMode::ColorDodge,
                    "color-burn" => MixBlendMode::ColorBurn,
                    "hard-light" => MixBlendMode::HardLight,
                    "soft-light" => MixBlendMode::SoftLight,
                    "hue" => MixBlendMode::Hue,
                    "saturation" => MixBlendMode::Saturation,
                    "color" => MixBlendMode::Color,
                    "luminosity" => MixBlendMode::Luminosity,
                    "plus-lighter" => MixBlendMode::PlusLighter,
                    _ => MixBlendMode::Normal,
                };
            }
        }
        "font-size" => {
            // Relative sizes scale the parent's *unadjusted* keyword size, so a
            // monospace parent's 13px adjustment is not compounded.
            let parent_kw = parent_style.map_or(Some(ROOT_FONT_SIZE_PX), |p| p.keyword_font_size);
            let parent_base = parent_kw.unwrap_or(parent_font_size);
            match &decl.value {
                PropertyValue::Percent(pct) if pct.is_finite() => {
                    computed.font_size = (parent_base * (pct / 100.0)).clamp(1.0, 512.0);
                    computed.keyword_font_size = parent_kw.map(|_| computed.font_size);
                }
                PropertyValue::Em(em) if em.is_finite() => {
                    computed.font_size = (parent_base * em).clamp(1.0, 512.0);
                    computed.keyword_font_size = parent_kw.map(|_| computed.font_size);
                }
                // In `font-size` these measure the parent's font.
                PropertyValue::FontRel(n, unit) if n.is_finite() => {
                    let px = parent_style.map_or(parent_font_size * n * unit.em_estimate(), |p| {
                        crate::font_units::font_rel_px(*n, *unit, &p.font_family, p.font_weight, p.font_style_italic, parent_font_size)
                    });
                    computed.font_size = px.clamp(1.0, 512.0);
                    computed.keyword_font_size = None;
                }
                PropertyValue::Keyword(k) => {
                    let size = match k.to_ascii_lowercase().as_str() {
                        "xx-small" => Some(9.0),
                        "x-small" => Some(10.0),
                        "small" => Some(13.0),
                        "medium" => Some(16.0),
                        "large" => Some(18.0),
                        "x-large" => Some(24.0),
                        "xx-large" => Some(32.0),
                        "xxx-large" => Some(48.0),
                        "smaller" => Some((parent_base / 1.2).max(1.0)),
                        "larger" => Some((parent_base * 1.2).min(512.0)),
                        _ => None,
                    };
                    if let Some(size) = size {
                        computed.font_size = size;
                        let relative = matches!(k.to_ascii_lowercase().as_str(), "smaller" | "larger");
                        computed.keyword_font_size = if relative { parent_kw.map(|_| size) } else { Some(size) };
                    }
                }
                other => {
                    if let Some(px) = resolve_px(other, parent_font_size) {
                        computed.font_size = px.clamp(1.0, 512.0);
                        computed.keyword_font_size = None;
                    }
                }
            }
        }
        "font-weight" => {
            match &decl.value {
                PropertyValue::Keyword(k) => match k.to_ascii_lowercase().as_str() {
                    "bold" => computed.font_weight = 700,
                    "normal" | "initial" => computed.font_weight = 400,
                    // Relative weights (CSS Fonts 4 §2.2 table).
                    "bolder" => {
                        let p = parent_style.map(|p| p.font_weight).unwrap_or(400);
                        computed.font_weight = match p {
                            0..350 => 400,
                            350..550 => 700,
                            _ => 900,
                        };
                    }
                    "lighter" => {
                        let p = parent_style.map(|p| p.font_weight).unwrap_or(400);
                        computed.font_weight = match p {
                            0..550 => 100,
                            550..750 => 400,
                            _ => 700,
                        };
                    }
                    "inherit" | "unset" => {
                        computed.font_weight = parent_style.map(|p| p.font_weight).unwrap_or(400);
                    }
                    _ => {}
                },
                PropertyValue::Number(n) if n.is_finite() => {
                    computed.font_weight = n.clamp(100.0, 900.0) as u16;
                }
                _ => {}
            }
            font_dirty = true;
        }
        "font-style" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "italic" | "oblique" => computed.font_style_italic = true,
                    "normal" => computed.font_style_italic = false,
                    _ => {}
                }
                font_dirty = true;
            }
        }
        "text-decoration" | "text-decoration-line" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "underline" => computed.text_decoration_underline = true,
                    "none" | "initial" | "unset" => computed.text_decoration_underline = false,
                    "inherit" => {
                        computed.text_decoration_underline = parent_style.is_some_and(|p| p.text_decoration_underline);
                    }
                    _ => {}
                }
            }
        }
        "text-align" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "center" => computed.text_align = TextAlign::Center,
                    "right" | "end" => computed.text_align = TextAlign::Right,
                    "left" | "start" => computed.text_align = TextAlign::Left,
                    _ => {}
                }
            }
        }
        // A unitless line-height inherits as the number, not as the pixels it yields
        // here (CSS 2 §10.8.1): children with a different font-size rescale it.
        "line-height" => match &decl.value {
            PropertyValue::Number(n) if n.is_finite() && *n >= 0.0 => {
                computed.line_height_factor = Some(*n);
                computed.line_height = (*n * elem_fs).max(crate::values::LINE_HEIGHT_ZERO);
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("normal") => {
                computed.line_height_factor = None;
                computed.line_height = 0.0;
            }
            other => {
                if let Some(px) = resolve_px(other, elem_fs) {
                    computed.line_height_factor = None;
                    computed.line_height = px.max(crate::values::LINE_HEIGHT_ZERO);
                }
            }
        },
        "flex-direction" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                computed.flex_direction_column = low.starts_with("column");
                computed.flex_reverse = low.ends_with("reverse");
            }
        }
        "flex-wrap" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.flex_wrap = !k.eq_ignore_ascii_case("nowrap");
                computed.flex_wrap_balance = k.eq_ignore_ascii_case("balance");
                computed.flex_wrap_reverse = k.trim().eq_ignore_ascii_case("wrap-reverse");
            }
        }
        "flex-flow" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                // `flex-flow: <direction> || <wrap>`; a part left out goes back to its
                // initial value (`row`, `nowrap`).
                let low = k.to_ascii_lowercase();
                let (mut col, mut rev, mut wrap, mut wrap_rev) = (false, false, false, false);
                for t in low.split_whitespace() {
                    match t {
                        "row" => (col, rev) = (false, false),
                        "row-reverse" => (col, rev) = (false, true),
                        "column" => (col, rev) = (true, false),
                        "column-reverse" => (col, rev) = (true, true),
                        "nowrap" => (wrap, wrap_rev) = (false, false),
                        "wrap" => (wrap, wrap_rev) = (true, false),
                        "wrap-reverse" => (wrap, wrap_rev) = (true, true),
                        _ => {}
                    }
                }
                computed.flex_direction_column = col;
                computed.flex_reverse = rev;
                computed.flex_wrap = wrap;
                computed.flex_wrap_reverse = wrap_rev;
                computed.flex_wrap_balance = false;
            }
        }
        "grid-template-columns" => match &decl.value {
            PropertyValue::GridAutoFit(min_px) => {
                computed.grid_auto_fit_min = min_px.max(40.0);
                computed.grid_tracks.clear();
                computed.grid_cols = 2;
            }
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("none") => {
                computed.grid_tracks.clear();
                computed.grid_cols = 1;
                computed.grid_auto_fit_min = 0.0;
            }
            val => {
                computed.grid_col_line_names = grid_line_names_from_value(val);
                if let Some(parsed) = grid_tracks_from_value(val) {
                    if parsed.is_empty() {
                        computed.grid_cols = 1;
                        computed.grid_tracks.clear();
                    } else {
                        computed.grid_cols = parsed.len();
                        computed.grid_tracks = parsed;
                    }
                    computed.grid_auto_fit_min = 0.0;
                }
            }
        },
        "grid-template-rows" => {
            computed.grid_row_line_names = grid_line_names_from_value(&decl.value);
            if matches!(&decl.value, PropertyValue::Keyword(k) if k.trim().eq_ignore_ascii_case("none")) {
                computed.grid_rows.clear();
            } else if let Some(parsed) = grid_tracks_from_value(&decl.value) {
                computed.grid_rows = parsed;
            }
        }
        "grid-auto-columns" => {
            if let Some(parsed) = grid_tracks_from_value(&decl.value) {
                computed.grid_auto_columns = parsed;
            }
        }
        "grid-auto-rows" => {
            if let Some(parsed) = grid_tracks_from_value(&decl.value) {
                computed.grid_auto_rows = parsed;
            }
        }
        "grid-auto-flow" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                computed.grid_auto_flow_column = low.contains("column");
                computed.grid_auto_flow_dense = low.contains("dense");
            }
        }
        "grid-template-areas" => match &decl.value {
            PropertyValue::GridAreas(rows) => {
                computed.grid_template_areas = rows.clone();
                if let Some(first_row) = rows.first() {
                    let mut distinct = std::collections::HashSet::new();
                    for tok in first_row {
                        if tok != "." {
                            distinct.insert(tok.as_str());
                        }
                    }
                    if distinct.len() >= 2 && computed.grid_tracks.is_empty() {
                        computed.grid_cols = first_row.len();
                    }
                }
            }
            PropertyValue::Keyword(k) if k.trim().eq_ignore_ascii_case("none") => {
                computed.grid_template_areas.clear();
            }
            PropertyValue::Keyword(k) => {
                let first_row = k.split('"').nth(1).unwrap_or(k);
                let mut distinct_areas = std::collections::HashSet::new();
                for token in first_row.split_whitespace() {
                    if token != "." {
                        distinct_areas.insert(token);
                    }
                }
                let cols = distinct_areas.len();
                if cols >= 2 && computed.grid_tracks.is_empty() {
                    computed.grid_cols = cols;
                }
            }
            _ => {}
        },
        "grid-area" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let name = k.trim();
                if !name.is_empty() && !name.eq_ignore_ascii_case("auto") {
                    computed.grid_area = Some(name.to_string());
                }
            }
        }
        "grid-column" => match &decl.value {
            PropertyValue::GridLine(pl) => {
                computed.grid_col_start = pl.start;
                computed.grid_col_end = pl.end;
                computed.grid_col_start_name = None;
                computed.grid_col_end_name = None;
                if let Some(sp) = pl.span {
                    computed.grid_col_span = (sp as usize).max(1);
                } else if pl.end == Some(-1) {
                    computed.grid_col_span = 64;
                } else {
                    computed.grid_col_span = 1;
                }
            }
            PropertyValue::Number(n) if n.is_finite() => {
                computed.grid_col_span = (n.round() as usize).max(1);
            }
            PropertyValue::Keyword(k) => {
                if let Some(p) = parse_named_grid_placement(k) {
                    computed.grid_col_start = p.start;
                    computed.grid_col_end = p.end;
                    computed.grid_col_start_name = p.start_name;
                    computed.grid_col_end_name = p.end_name;
                    computed.grid_col_span = p.span.unwrap_or(1);
                }
            }
            _ => {}
        },
        "grid-column-start" => {
            if let Some(name) = grid_line_ident(&decl.value) {
                computed.grid_col_start = None;
                computed.grid_col_start_name = Some(name);
            } else if let Some(n) = unitless_number(&decl.value) {
                let v = n.round() as i16;
                if v != 0 {
                    computed.grid_col_start = Some(v);
                    computed.grid_col_start_name = None;
                }
            }
        }
        "grid-column-end" => {
            if let Some(name) = grid_line_ident(&decl.value) {
                computed.grid_col_end = None;
                computed.grid_col_end_name = Some(name);
            } else if let Some(n) = unitless_number(&decl.value) {
                let v = n.round() as i16;
                if v != 0 {
                    computed.grid_col_end = Some(v);
                    computed.grid_col_end_name = None;
                    if v == -1 {
                        computed.grid_col_span = 64;
                    } else if v > 1 {
                        let start = computed.grid_col_start.unwrap_or(1).max(1);
                        if v > start {
                            computed.grid_col_span = (v - start) as usize;
                        }
                    }
                }
            } else if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                if let Some(rest) = low.strip_prefix("span")
                    && let Ok(n) = rest.trim().parse::<usize>()
                {
                    computed.grid_col_span = n.max(1);
                }
            }
        }
        "grid-row" => match &decl.value {
            PropertyValue::GridLine(pl) => {
                computed.grid_row_start = pl.start;
                computed.grid_row_end = pl.end;
                computed.grid_row_start_name = None;
                computed.grid_row_end_name = None;
                if let Some(sp) = pl.span {
                    computed.grid_row_span = (sp as usize).max(1);
                } else {
                    computed.grid_row_span = 1;
                }
            }
            PropertyValue::Number(n) if n.is_finite() => {
                computed.grid_row_span = (n.round() as usize).max(1);
            }
            PropertyValue::Keyword(k) => {
                if let Some(p) = parse_named_grid_placement(k) {
                    computed.grid_row_start = p.start;
                    computed.grid_row_end = p.end;
                    computed.grid_row_start_name = p.start_name;
                    computed.grid_row_end_name = p.end_name;
                    computed.grid_row_span = p.span.unwrap_or(1);
                }
            }
            _ => {}
        },
        "grid-row-start" => {
            if let Some(name) = grid_line_ident(&decl.value) {
                computed.grid_row_start = None;
                computed.grid_row_start_name = Some(name);
            } else if let Some(n) = unitless_number(&decl.value) {
                let v = n.round() as i16;
                if v != 0 {
                    computed.grid_row_start = Some(v);
                    computed.grid_row_start_name = None;
                }
            }
        }
        "grid-row-end" => {
            if let Some(name) = grid_line_ident(&decl.value) {
                computed.grid_row_end = None;
                computed.grid_row_end_name = Some(name);
            } else if let Some(n) = unitless_number(&decl.value) {
                let v = n.round() as i16;
                if v != 0 {
                    computed.grid_row_end = Some(v);
                    computed.grid_row_end_name = None;
                    let start = computed.grid_row_start.unwrap_or(1).max(1);
                    if v > start {
                        computed.grid_row_span = (v - start) as usize;
                    }
                }
            } else if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                if let Some(rest) = low.strip_prefix("span")
                    && let Ok(n) = rest.trim().parse::<usize>()
                {
                    computed.grid_row_span = n.max(1);
                }
            }
        }
        "gap" => {
            if let PropertyValue::Percent(p) = &decl.value {
                computed.gap = 0.0;
                computed.row_gap = 0.0;
                computed.column_gap = 0.0;
                computed.row_gap_pct = Some(p.max(0.0));
                computed.column_gap_pct = Some(p.max(0.0));
            } else if let Some(px) = resolve_px(&decl.value, elem_fs) {
                let g = px.max(0.0);
                computed.gap = g;
                computed.row_gap = g;
                computed.column_gap = g;
                computed.row_gap_pct = None;
                computed.column_gap_pct = None;
            } else if is_normal_keyword(&decl.value) {
                computed.gap = 0.0;
                computed.row_gap = 0.0;
                computed.column_gap = 0.0;
                computed.row_gap_pct = None;
                computed.column_gap_pct = None;
            }
        }
        "column-gap" => {
            if let PropertyValue::Percent(p) = &decl.value {
                computed.column_gap = 0.0;
                computed.column_gap_pct = Some(p.max(0.0));
            } else if let Some(px) = resolve_px(&decl.value, elem_fs) {
                computed.column_gap = px.max(0.0);
                computed.column_gap_pct = None;
            } else if is_normal_keyword(&decl.value) {
                computed.column_gap = 0.0;
                computed.column_gap_pct = None;
            }
        }
        "row-gap" => {
            if let PropertyValue::Percent(p) = &decl.value {
                computed.row_gap = 0.0;
                computed.row_gap_pct = Some(p.max(0.0));
            } else if let Some(px) = resolve_px(&decl.value, elem_fs) {
                computed.row_gap = px.max(0.0);
                computed.row_gap_pct = None;
            } else if is_normal_keyword(&decl.value) {
                computed.row_gap = 0.0;
                computed.row_gap_pct = None;
            }
        }
        "container-type" | "container-name" | "container" => {
            let Some(text) = value_to_css(&decl.value) else {
                return font_dirty;
            };
            let text = text.trim();
            let low = text.to_ascii_lowercase();
            if matches!(low.as_str(), "initial" | "unset" | "inherit" | "revert" | "revert-layer") {
                // Not inherited: `inherit` takes the parent's value, the rest the initial one.
                let (kind, names) = match (low.as_str(), parent_style) {
                    ("inherit", Some(p)) => (p.container_type, p.container_names.clone()),
                    _ => (ContainerKind::Normal, Arc::from(Vec::<String>::new())),
                };
                if decl.name != "container-name" {
                    computed.container_type = kind;
                }
                if decl.name != "container-type" {
                    computed.container_names = names;
                }
                return font_dirty;
            }
            let (names_part, type_part) = match decl.name.as_str() {
                "container-type" => (None, Some(low.as_str())),
                "container-name" => (Some(text), None),
                // `container: <name> [ / <type> ]?`
                _ => match text.split_once('/') {
                    Some((n, t)) => (Some(n.trim()), Some(t.trim())),
                    None => (Some(text), Some("normal")),
                },
            };
            if let Some(t) = type_part {
                let lowered = t.to_ascii_lowercase();
                // `scroll-state` queries are not supported; its size part still counts.
                let words: Vec<&str> = lowered.split_ascii_whitespace().collect();
                let kind = if words.contains(&"size") {
                    ContainerKind::Size
                } else if words.contains(&"inline-size") {
                    ContainerKind::InlineSize
                } else if words.iter().all(|w| matches!(*w, "normal" | "scroll-state")) {
                    ContainerKind::Normal
                } else {
                    return font_dirty;
                };
                computed.container_type = kind;
            }
            if let Some(n) = names_part {
                let names: Vec<String> = n
                    .split_ascii_whitespace()
                    .filter(|w| !w.eq_ignore_ascii_case("none"))
                    .map(str::to_string)
                    .collect();
                computed.container_names = Arc::from(names);
            }
        }
        "box-sizing" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "border-box" => computed.box_sizing_border_box = true,
                    "inherit" => {
                        computed.box_sizing_border_box =
                            parent_style.is_some_and(|p| p.box_sizing_border_box);
                    }
                    "content-box" | "initial" | "unset" => {
                        computed.box_sizing_border_box = false;
                    }
                    _ => {}
                }
            }
        }
        "flex-grow" => {
            if let Some(n) = unitless_number(&decl.value) {
                computed.flex_grow = n.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Some(n) = unitless_number(&decl.value) {
                let s = n.max(0.0);
                computed.flex_shrink = s;
                computed.flex_shrink_zero = s <= 0.001;
            }
        }
        "flex-basis" => apply_length(&mut computed.flex_basis, &decl.value, elem_fs),
        "order" => {
            if let Some(n) = unitless_number(&decl.value) {
                computed.flex_order = n.round() as i32;
            }
        }
        "justify-content" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.justify_content_safe = is_safe_alignment(k);
                let low = align_keyword(&k.to_ascii_lowercase());
                computed.justify_center = low == "center" || low.ends_with(" center");
                computed.justify_space_between = low == "space-between";
                computed.justify_space_around = low == "space-around";
                computed.justify_space_evenly = low == "space-evenly";
                computed.justify_start = low == "flex-start" || low == "start" || low == "left";
                computed.justify_end = low == "flex-end" || low == "end" || low == "right";
            }
        }
        // align-items, align-content and justify-items are three different properties:
        // `align-content: center` on a single-line flex row must not centre its items.
        "align-items" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.align_items_safe = is_safe_alignment(k);
                let low = align_keyword(&k.to_ascii_lowercase());
                computed.align_center = low == "center" || low.ends_with(" center");
                computed.align_end = low == "flex-end" || low == "end" || low.ends_with(" end");
                computed.align_start = is_align_start_keyword(&low);
                computed.align_items_baseline = low.ends_with("baseline");
            }
        }
        // The legacy WebKit box (`display: -webkit-box`, still on many mobile sites):
        // `-webkit-box-align`, `-webkit-box-pack`, `-webkit-box-flex`,
        // `-webkit-box-ordinal-group` and `-webkit-box-direction` map onto flexbox.
        "-webkit-box-align" | "box-align" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                computed.align_center = low == "center";
                computed.align_end = low == "end";
                computed.align_start = low == "start" || low == "baseline";
                computed.align_items_baseline = low == "baseline";
            }
        }
        "-webkit-box-pack" | "box-pack" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                computed.justify_center = low == "center";
                computed.justify_end = low == "end";
                computed.justify_space_between = low == "justify";
                computed.justify_space_around = false;
                computed.justify_space_evenly = false;
            }
        }
        "-webkit-box-flex" | "box-flex" => {
            if let Some(n) = unitless_number(&decl.value) {
                computed.webkit_box_flex = n.max(0.0);
            }
        }
        "-webkit-box-ordinal-group" | "box-ordinal-group" => {
            if let Some(n) = unitless_number(&decl.value) {
                computed.flex_order = n.round() as i32;
            }
        }
        "-webkit-box-direction" | "box-direction" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.flex_reverse = k.eq_ignore_ascii_case("reverse");
            }
        }
        "align-content" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                set_align_content(computed, &align_keyword(&k.to_ascii_lowercase()));
            }
        }
        "justify-items" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = align_keyword(&k.to_ascii_lowercase());
                computed.justify_items_center = low == "center" || low.ends_with(" center");
                computed.justify_items_end = low == "end" || low == "flex-end" || low == "right";
            }
        }
        "place-items" | "place-content" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let (first, second) = split_place_value(&k.to_ascii_lowercase());
                let (first, second) = (first.as_str(), second.as_str());
                if decl.name == "place-items" {
                    computed.align_center = first == "center";
                    computed.align_end = first == "end" || first == "flex-end";
                    computed.align_start = is_align_start_keyword(first);
                    computed.align_items_baseline = first.ends_with("baseline");
                    computed.justify_items_center = second == "center";
                    computed.justify_items_end = second == "end" || second == "flex-end";
                } else {
                    set_align_content(computed, first);
                    computed.justify_center = second == "center";
                    computed.justify_end = second == "end" || second == "flex-end";
                    computed.justify_space_between = second == "space-between";
                    computed.justify_space_around = second == "space-around";
                    computed.justify_space_evenly = second == "space-evenly";
                    computed.justify_start = second == "start" || second == "flex-start" || second == "left";
                }
            }
        }
        "align-self" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.align_self = parse_align_self(&align_keyword(&k.to_ascii_lowercase()));
                computed.align_self_safe = is_safe_alignment(k);
            }
        }
        "justify-self" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.justify_self = parse_align_self(&align_keyword(&k.to_ascii_lowercase()));
                computed.justify_self_safe = is_safe_alignment(k);
            }
        }
        "place-self" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let (first, second) = split_place_value(&k.to_ascii_lowercase());
                let (first, second) = (first.as_str(), second.as_str());
                computed.align_self = parse_align_self(first);
                computed.justify_self = parse_align_self(second);
            }
        }
        "overflow-anchor" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.trim().to_ascii_lowercase().as_str() {
                    "none" => computed.overflow_anchor_none = true,
                    "auto" => computed.overflow_anchor_none = false,
                    _ => {}
                }
            }
        }
        "touch-action" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                use crate::values::{TOUCH_PAN_X, TOUCH_PAN_Y};
                let mut allowed = 0u8;
                let mut ok = true;
                for word in k.split_ascii_whitespace() {
                    match word.to_ascii_lowercase().as_str() {
                        "auto" | "manipulation" => allowed |= TOUCH_PAN_X | TOUCH_PAN_Y,
                        "none" | "pinch-zoom" => {}
                        "pan-x" | "pan-left" | "pan-right" => allowed |= TOUCH_PAN_X,
                        "pan-y" | "pan-up" | "pan-down" => allowed |= TOUCH_PAN_Y,
                        _ => ok = false,
                    }
                }
                if ok {
                    computed.touch_action = allowed;
                }
            }
        }
        "pointer-events" => {
            // `auto` parses as a length-like `auto`, not a keyword: every value but `none`
            // turns hit testing back on (YouTube's top bar is `none` then `auto`).
            computed.pointer_events_none = matches!(&decl.value, PropertyValue::Keyword(k) if k.trim().eq_ignore_ascii_case("none"));
        }
        "visibility" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.visibility_hidden = k.eq_ignore_ascii_case("hidden") || k.eq_ignore_ascii_case("collapse");
            }
        }
        "float" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                let low = k.to_ascii_lowercase();
                computed.float_mode = match low.as_str() {
                    "left" | "inline-start" => FloatMode::Left,
                    "right" | "inline-end" => FloatMode::Right,
                    _ => FloatMode::None,
                };
            }
        }
        "image-orientation" => {
            // `from-image` (the initial value) or `none`; the CSS 3 angle forms are
            // treated as `from-image`, as browsers do.
            if let Some(text) = value_to_css(&decl.value) {
                computed.image_orientation_none = text.trim().eq_ignore_ascii_case("none");
            }
        }
        "list-style" | "list-style-type" | "list-style-position" | "list-style-image" | "counter-reset"
        | "counter-increment" | "counter-set" | "quotes" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                crate::lists::apply_list_property(computed, decl.name.as_str(), k);
            }
        }
        "font-family" => match &decl.value {
            PropertyValue::FontFamily(list) => {
                computed.font_family = list.as_slice().into();
                font_dirty = true;
            }
            // A single family name reached through `var()`.
            PropertyValue::Keyword(k) if !k.contains('(') && !k.trim().is_empty() => {
                let name = k.trim().trim_matches(['"', '\'']).to_string();
                if !matches!(name.to_ascii_lowercase().as_str(), "inherit" | "initial" | "unset" | "revert") {
                    computed.font_family = std::sync::Arc::from([name]);
                    font_dirty = true;
                }
            }
            _ => {}
        },
        "-nirvana-border-spacing-h" => {
            if let Some(px) = resolve_px(&decl.value, elem_fs) {
                computed.border_spacing_h = px.max(0.0);
            }
        }
        "-nirvana-border-spacing-v" => {
            if let Some(px) = resolve_px(&decl.value, elem_fs) {
                computed.border_spacing_v = px.max(0.0);
            }
        }
        "border-spacing" => {
            if let Some(px) = resolve_px(&decl.value, elem_fs) {
                computed.border_spacing_h = px.max(0.0);
                computed.border_spacing_v = px.max(0.0);
            }
        }
        "table-layout" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "fixed" => computed.table_layout_fixed = true,
                    "auto" => computed.table_layout_fixed = false,
                    _ => {}
                }
            }
        }
        "border-collapse" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                match k.to_ascii_lowercase().as_str() {
                    "collapse" => computed.border_collapse = true,
                    "separate" => computed.border_collapse = false,
                    _ => {}
                }
            }
        }
        "letter-spacing" => match &decl.value {
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("normal") => {
                computed.letter_spacing = 0.0
            }
            other => {
                if let Some(px) = resolve_px(other, elem_fs) {
                    computed.letter_spacing = px;
                }
            }
        },
        "word-spacing" => match &decl.value {
            PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("normal") => {
                computed.word_spacing = 0.0
            }
            other => {
                if let Some(px) = resolve_px(other, elem_fs) {
                    computed.word_spacing = px;
                }
            }
        },
        "white-space" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.white_space = match k.to_ascii_lowercase().as_str() {
                    "nowrap" => WhiteSpace::Nowrap,
                    "pre" => WhiteSpace::Pre,
                    "pre-wrap" | "break-spaces" => WhiteSpace::PreWrap,
                    "pre-line" => WhiteSpace::PreLine,
                    _ => WhiteSpace::Normal,
                };
            }
        }
        "content" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                crate::lists::apply_list_property(computed, "content", k);
            }
        }
        "text-transform" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.text_transform = match k.to_ascii_lowercase().as_str() {
                    "uppercase" => TextTransform::Uppercase,
                    "lowercase" => TextTransform::Lowercase,
                    "capitalize" => TextTransform::Capitalize,
                    "none" => TextTransform::None,
                    _ => return false,
                };
            }
        }
        "appearance" | "-webkit-appearance" | "-moz-appearance" => {
            if let PropertyValue::Keyword(k) = &decl.value {
                computed.appearance_none = k.eq_ignore_ascii_case("none");
            }
        }
        "opacity" => {
            let alpha = match &decl.value {
                PropertyValue::Percent(pct) if pct.is_finite() => Some((*pct / 100.0).clamp(0.0, 1.0)),
                other => unitless_number(other).map(|n| n.clamp(0.0, 1.0)),
            };
            if let Some(a) = alpha {
                computed.opacity = a;
            }
        }
        _ => {}
    }

    font_dirty
}

#[inline]
/// `[name]` line names carried by a track-list value (empty for unnamed lists).
fn grid_line_names_from_value(val: &PropertyValue) -> Vec<(u16, String)> {
    match val {
        PropertyValue::GridTracksNamed(_, names) => names.clone(),
        _ => Vec::new(),
    }
}

/// A custom-ident grid line (`grid-column-end: content-end`); not `auto`, `span ...`
/// or an unresolved `var()`.
fn grid_line_ident(val: &PropertyValue) -> Option<String> {
    let PropertyValue::Keyword(k) = val else { return None };
    let t = k.trim();
    let is_ident = !t.is_empty()
        && !t.contains(['(', ' ', '/'])
        && !t.eq_ignore_ascii_case("auto")
        && t.parse::<f32>().is_err()
        && t.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '-');
    is_ident.then(|| t.to_string())
}

/// A grid placement whose sides may name lines (`content`, `full-start / full-end`).
struct NamedGridPlacement {
    start: Option<i16>,
    end: Option<i16>,
    start_name: Option<String>,
    end_name: Option<String>,
    span: Option<usize>,
}

/// SVG presentation properties the SVG renderer reads from the page's CSS.
const SVG_PRESENTATION_PROPS: [&str; 17] = [
    "text-anchor",
    "dominant-baseline",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-opacity",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-miterlimit",
    "fill-opacity",
    "fill-rule",
    "clip-rule",
    "stop-opacity",
    "opacity",
    "visibility",
    "display",
    "paint-order",
];

/// A declared value as SVG attribute text.
fn svg_decl_text(v: &PropertyValue) -> Option<String> {
    Some(match v {
        PropertyValue::Keyword(k) => k.trim().to_string(),
        PropertyValue::Px(p) => format!("{p}"),
        PropertyValue::Number(n) => format!("{n}"),
        PropertyValue::Percent(p) => format!("{p}%"),
        PropertyValue::Color(c) => format!("rgba({},{},{},{})", c.r, c.g, c.b, c.a as f32 / 255.0),
        _ => return None,
    })
}

/// Puts the `translate`, `rotate` and `scale` properties in front of the `transform`
/// list (CSS Transforms 2: translate, rotate, scale, then transform).
fn fold_individual_transforms(computed: &mut ComputedValues) {
    if computed.indiv_translate.is_empty() && computed.indiv_rotate.is_empty() && computed.indiv_scale.is_empty() {
        return;
    }
    let mut ops = Vec::new();
    ops.extend(computed.indiv_translate.iter().cloned());
    ops.extend(computed.indiv_rotate.iter().cloned());
    ops.extend(computed.indiv_scale.iter().cloned());
    let t = computed.transform;
    if !t.is_identity() {
        ops.push(crate::effects::TransformOp::Translate(Length::Px(t.tx), Length::Px(t.ty), 0.0));
        if (t.scale_x - 1.0).abs() > 1e-4 || (t.scale_y - 1.0).abs() > 1e-4 {
            ops.push(crate::effects::TransformOp::Scale(t.scale_x, t.scale_y, 1.0));
        }
        computed.transform = Transform2d::default();
    }
    ops.append(&mut computed.transform_ops);
    computed.transform_ops = ops;
}

/// Parses `grid-column` / `grid-row` text that names lines (CSS Grid §8.3). A single
/// `<custom-ident>` sets both sides to that name: the start resolves to `name-start`
/// (or `name`), the end to `name-end` (or `name`).
fn parse_named_grid_placement(text: &str) -> Option<NamedGridPlacement> {
    if text.contains('(') {
        return None;
    }
    let side = |part: &str| -> (Option<i16>, Option<String>, Option<usize>) {
        let words: Vec<&str> = part.split_whitespace().collect();
        if let Some(pos) = words.iter().position(|w| w.eq_ignore_ascii_case("span")) {
            let n = words.get(pos + 1).and_then(|w| w.parse::<usize>().ok()).unwrap_or(1);
            return (None, None, Some(n.clamp(1, 64)));
        }
        let mut line = None;
        let mut name = None;
        for w in words {
            if let Ok(n) = w.parse::<i16>() {
                if n != 0 {
                    line = Some(n);
                }
            } else if !w.eq_ignore_ascii_case("auto") {
                name = Some(w.to_string());
            }
        }
        (line, name, None)
    };
    let mut parts = text.splitn(2, '/');
    let (s_line, s_name, s_span) = side(parts.next().unwrap_or(""));
    let right = parts.next();
    let (e_line, e_name, e_span) = match right {
        Some(r) => side(r),
        // `grid-column: name` ends at the same name; a lone number or span leaves end auto.
        None => (None, s_name.clone(), None),
    };
    if s_name.is_none() && e_name.is_none() {
        return None;
    }
    Some(NamedGridPlacement {
        start: s_line,
        end: e_line,
        start_name: s_name,
        end_name: e_name,
        span: s_span.or(e_span),
    })
}

fn grid_tracks_from_value(val: &PropertyValue) -> Option<Vec<GridTrack>> {
    Some(match val {
        PropertyValue::GridTracks(defs) | PropertyValue::GridTracksNamed(defs, _) => {
            defs.iter().map(grid_track_from_def).collect()
        }
        PropertyValue::Px(px) => vec![GridTrack::Px(px.max(0.0))],
        PropertyValue::Percent(pct) => vec![GridTrack::Percent(pct.max(0.0))],
        PropertyValue::Auto => vec![GridTrack::Auto],
        PropertyValue::Keyword(k) => {
            let low = k.trim().to_ascii_lowercase();
            if low == "auto" {
                vec![GridTrack::Auto]
            } else if low == "min-content" {
                vec![GridTrack::MinContent]
            } else if low == "max-content" || low == "fit-content" {
                vec![GridTrack::MaxContent]
            } else if let Some(fr_str) = low.strip_suffix("fr")
                && let Ok(n) = fr_str.trim().parse::<f32>()
                && n.is_finite()
            {
                vec![GridTrack::Fr(n.max(0.01))]
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

#[inline]
fn grid_track_from_def(def: &GridTrackDef) -> GridTrack {
    match *def {
        GridTrackDef::Px(v) => GridTrack::Px(v),
        GridTrackDef::Percent(v) => GridTrack::Percent(v),
        GridTrackDef::Fr(v) => GridTrack::Fr(v),
        GridTrackDef::Auto => GridTrack::Auto,
        GridTrackDef::MinContent => GridTrack::MinContent,
        GridTrackDef::MaxContent => GridTrack::MaxContent,
        GridTrackDef::MinMax(a, b) => GridTrack::MinMax(a, b),
        GridTrackDef::MinMaxPx(a, b) => GridTrack::MinMaxPx(a, b),
    }
}

#[inline]
fn unitless_number(val: &PropertyValue) -> Option<f32> {
    match val {
        PropertyValue::Number(n) if n.is_finite() => Some(*n),
        // The CSS parser normalizes bare `0` into `Px(0.0)` for length properties;
        // numeric properties (`opacity: 0`, `z-index: 0`, `flex-shrink: 0`, `order: 0`) accept it as 0.0.
        PropertyValue::Px(p) if *p == 0.0 => Some(0.0),
        _ => None,
    }
}

fn is_normal_keyword(val: &PropertyValue) -> bool {
    matches!(val, PropertyValue::Keyword(k) if k.eq_ignore_ascii_case("normal"))
}

/// Whether `name` is one of CSS UI 4's appearance-disabling properties: the backgrounds
/// and borders (not `border-collapse` or `border-spacing`, which are table layout).
fn disables_appearance(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("background") || (n.starts_with("border") && n != "border-collapse" && n != "border-spacing")
}

/// A control whose native look gives way to a primitive one when an author styles its
/// background or border (HTML §15.5): buttons, text fields, colour wells, list boxes,
/// text areas, meters and progress bars. Check boxes, radios, sliders and drop-down
/// selects keep their native look.
fn devolvable_widget(dom: &DomTree, id: Id<Node>) -> bool {
    let Some(tag) = dom.tag_name(id) else { return false };
    match tag.to_ascii_lowercase().as_str() {
        "button" | "textarea" | "meter" | "progress" => true,
        "select" => {
            dom.get_attribute(id, "multiple").is_some()
                || dom.get_attribute(id, "size").and_then(|s| s.trim().parse::<u32>().ok()).is_some_and(|n| n > 1)
        }
        "input" => !matches!(
            dom.get_attribute(id, "type").unwrap_or("").trim().to_ascii_lowercase().as_str(),
            "checkbox" | "radio" | "range" | "hidden" | "file" | "image"
        ),
        _ => false,
    }
}

/// The line height that `lh` refers to: `normal` counts as 1.2 times the font size.
fn used_line_height_px(cs: &ComputedValues) -> f32 {
    match cs.line_height_factor {
        Some(f) => f * cs.font_size,
        None if cs.line_height > 0.0 => cs.line_height,
        None => cs.font_size * 1.2,
    }
}

fn resolve_px(val: &PropertyValue, ref_font_size: f32) -> Option<f32> {
    let raw = match val {
        PropertyValue::Px(p) => Some(*p),
        PropertyValue::Number(n) if *n == 0.0 => Some(0.0),
        PropertyValue::Em(e) => Some(*e * ref_font_size),
        PropertyValue::Rem(r) => Some(*r * rem_px()),
        PropertyValue::Lh(l) => Some(*l * ACTIVE_LH_PX.with(Cell::get)),
        PropertyValue::FontRel(n, unit) => Some(ACTIVE_FONT.with(|f| {
            let f = f.borrow();
            crate::font_units::font_rel_px(*n, *unit, f.0.as_deref().unwrap_or_default(), f.1, f.2, ref_font_size)
        })),
        PropertyValue::Pt(pt) => Some(*pt * (4.0 / 3.0)),
        PropertyValue::Vw(vw) => Some(*vw * ACTIVE_VW_PX.with(Cell::get)),
        PropertyValue::Vh(vh) => Some(*vh * ACTIVE_VH_PX.with(Cell::get)),
        // Where only pixels make sense, a percentage inside calc() refers to the font
        // size (right for font-size and line-height, the main users of this path).
        PropertyValue::Calc(node) => Some(node.eval(&calc_context(ref_font_size, ref_font_size))),
        _ => None,
    };
    raw.filter(|v| v.is_finite())
}

/// One radius length: pixels plus a percentage of the box's side. Negative lengths are
/// invalid (CSS Backgrounds 3 §5.1).
fn radius_len(v: &PropertyValue, fs: f32) -> Option<crate::values::RadiusLen> {
    use crate::values::RadiusLen;
    let r = match v {
        PropertyValue::Percent(p) => RadiusLen { px: 0.0, pct: *p },
        PropertyValue::Calc(node) => {
            // The expression is linear in the percentage basis.
            let at0 = node.eval(&calc_context(fs, 0.0));
            let at100 = node.eval(&calc_context(fs, 100.0));
            RadiusLen { px: at0, pct: at100 - at0 }
        }
        other => RadiusLen::px(resolve_px(other, fs)?),
    };
    let negative = (r.px < 0.0 && r.pct <= 0.0) || (r.pct < 0.0 && r.px <= 0.0);
    (r.px.is_finite() && r.pct.is_finite() && !negative).then_some(r)
}

/// Splits radius text at top-level spaces, keeping `/` as its own part.
fn split_radius_text(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            '/' if depth == 0 => {
                if !cur.trim().is_empty() {
                    parts.push(cur.trim().to_string());
                }
                cur.clear();
                parts.push("/".to_string());
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.trim().is_empty() {
                    parts.push(cur.trim().to_string());
                }
                cur.clear();
            }
            c => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    parts
}

/// Reads one length of radius text (`8px`, `50%`, `calc(10% + 2px)`).
fn radius_len_text(part: &str, fs: f32) -> Option<crate::values::RadiusLen> {
    let decl = nirvana_css::parser::parse_inline_declarations(&format!("width:{part}"));
    radius_len(&decl.first()?.value, fs)
}

/// Expands 1–4 radii the way margins are (top-left, top-right, bottom-right,
/// bottom-left).
fn expand_four<T: Copy>(v: &[T]) -> Option<[T; 4]> {
    Some(match v {
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d] => [*a, *b, *c, *d],
        _ => return None,
    })
}

/// Applies `border-radius` or one of its corner longhands (CSS Backgrounds 3 §5.1). An
/// invalid value leaves the radii as they were.
pub(crate) fn apply_radius_decl(computed: &mut ComputedValues, name: &str, value: &PropertyValue, fs: f32) {
    let base = name.strip_prefix("-webkit-").unwrap_or(name);
    let corner = match base {
        "border-top-left-radius" | "border-start-start-radius" => Some(0),
        "border-top-right-radius" | "border-start-end-radius" => Some(1),
        "border-bottom-right-radius" | "border-end-end-radius" => Some(2),
        "border-bottom-left-radius" | "border-end-start-radius" => Some(3),
        _ => None,
    };
    let parts: Vec<String> = match value {
        PropertyValue::Keyword(k) => split_radius_text(k),
        _ => Vec::new(),
    };
    if let Some(i) = corner {
        let pair = if parts.is_empty() {
            let r = radius_len(value, fs);
            r.map(|r| (r, r))
        } else {
            match parts.as_slice() {
                [a] => radius_len_text(a, fs).map(|r| (r, r)),
                [a, b] => radius_len_text(a, fs).zip(radius_len_text(b, fs)),
                _ => None,
            }
        };
        if let Some(pair) = pair {
            computed.corner_radii[i] = pair;
            computed.sync_radius_mirror();
        }
        return;
    }
    if parts.is_empty() {
        if let Some(r) = radius_len(value, fs) {
            computed.set_uniform_radius(r);
        }
        return;
    }
    let slash = parts.iter().position(|p| p == "/");
    let (h, v) = match slash {
        Some(i) => (&parts[..i], &parts[i + 1..]),
        None => (&parts[..], &parts[..]),
    };
    let read = |list: &[String]| -> Option<[crate::values::RadiusLen; 4]> {
        let lens: Option<Vec<_>> = list.iter().map(|p| radius_len_text(p, fs)).collect();
        expand_four(&lens?)
    };
    if let (Some(h), Some(v)) = (read(h), read(v)) {
        computed.corner_radii = [(h[0], v[0]), (h[1], v[1]), (h[2], v[2]), (h[3], v[3])];
        computed.sync_radius_mirror();
    }
}

fn calc_context(font_size: f32, percent_basis: f32) -> nirvana_css::calc::CalcContext {
    let mut cx = nirvana_css::calc::CalcContext::new(
        font_size,
        rem_px(),
        ACTIVE_VW_PX.with(Cell::get) * 100.0,
        ACTIVE_VH_PX.with(Cell::get) * 100.0,
        percent_basis,
    );
    cx.container = active_container_basis();
    cx
}

/// Resolves the font- and viewport-relative parts of a math expression, keeping the
/// percentage part symbolic for layout.
fn calc_to_length(node: &nirvana_css::calc::CalcNode, font_size: f32) -> Length {
    if !node.has_percent() {
        return Length::Px(node.eval(&calc_context(font_size, 0.0)));
    }
    match reduce_calc(node, font_size) {
        Some(c) if c.op == CalcOp::Linear && c.args[0].0 == 0.0 => Length::Percent(c.args[0].1),
        Some(c) => Length::Calc(c),
        // Deeper nesting than CalcLength holds: resolve against the viewport width,
        // the usual containing block of a mobile page.
        None => Length::Px(node.eval(&calc_context(font_size, ACTIVE_VW_PX.with(Cell::get) * 100.0))),
    }
}

fn reduce_calc(node: &nirvana_css::calc::CalcNode, font_size: f32) -> Option<CalcLength> {
    use nirvana_css::calc::CalcNode;
    let linear_of = |c: CalcLength| (c.op == CalcOp::Linear).then_some(c.args[0]);
    let gather = |op: CalcOp, args: &[CalcNode]| -> Option<CalcLength> {
        if args.is_empty() || args.len() > 3 {
            return None;
        }
        let mut out = CalcLength { op, args: [(0.0, 0.0); 3], len: args.len() as u8 };
        for (i, a) in args.iter().enumerate() {
            out.args[i] = linear_of(reduce_calc(a, font_size)?)?;
        }
        Some(out)
    };
    match node {
        CalcNode::Leaf(t) => {
            let mut px_only = *t;
            px_only.pct = 0.0;
            let px = CalcNode::Leaf(px_only).eval(&calc_context(font_size, 0.0));
            Some(CalcLength::linear(px, t.pct))
        }
        CalcNode::Min(args) => gather(CalcOp::Min, args),
        CalcNode::Max(args) => gather(CalcOp::Max, args),
        CalcNode::Clamp(a, b, c) => gather(CalcOp::Clamp, &[(**a).clone(), (**b).clone(), (**c).clone()]),
        CalcNode::Scale(inner, k) => {
            let mut c = reduce_calc(inner, font_size)?;
            for arg in c.args.iter_mut() {
                *arg = (arg.0 * k, arg.1 * k);
            }
            if *k < 0.0 {
                c.op = match c.op {
                    CalcOp::Min => CalcOp::Max,
                    CalcOp::Max => CalcOp::Min,
                    CalcOp::Clamp => return None,
                    CalcOp::Linear => CalcOp::Linear,
                };
            }
            Some(c)
        }
        CalcNode::Sum(parts) => {
            // Linear terms add into every argument of at most one min/max/clamp.
            let mut offset = (0.0f32, 0.0f32);
            let mut shaped: Option<CalcLength> = None;
            for p in parts {
                let c = reduce_calc(p, font_size)?;
                if c.op == CalcOp::Linear {
                    offset.0 += c.args[0].0;
                    offset.1 += c.args[0].1;
                } else if shaped.is_none() {
                    shaped = Some(c);
                } else {
                    return None;
                }
            }
            let mut out = shaped.unwrap_or(CalcLength::linear(0.0, 0.0));
            let n = (out.len as usize).max(1);
            for arg in out.args.iter_mut().take(n) {
                arg.0 += offset.0;
                arg.1 += offset.1;
            }
            Some(out)
        }
    }
}

fn apply_padding(target: &mut Length, value: &PropertyValue, font_size: f32) {
    if let PropertyValue::Percent(pct) = value
        && pct.is_finite()
    {
        *target = Length::Percent(*pct);
    } else if let PropertyValue::Calc(node) = value {
        *target = match calc_to_length(node, font_size) {
            Length::Px(p) => Length::Px(p.max(0.0)),
            other => other,
        };
    } else if let Some(p) = resolve_px(value, font_size) {
        *target = Length::Px(p.max(0.0));
    }
}

fn apply_length(target: &mut Length, value: &PropertyValue, font_size: f32) {
    match value {
        PropertyValue::Auto => *target = Length::Auto,
        PropertyValue::Percent(pct) if pct.is_finite() => *target = Length::Percent(*pct),
        PropertyValue::Calc(node) => *target = calc_to_length(node, font_size),
        other => {
            if let Some(p) = resolve_px(other, font_size) {
                *target = Length::Px(p);
            }
        }
    }
}

fn parse_css_len_str(s: &str, elem_fs: f32) -> Option<f32> {
    let t = s.trim();
    if let Some(v) = t.strip_suffix("px") {
        v.trim().parse::<f32>().ok()
    } else if let Some(v) = t.strip_suffix("rem") {
        v.trim().parse::<f32>().ok().map(|r| r * rem_px())
    } else if let Some(v) = t.strip_suffix("em") {
        v.trim().parse::<f32>().ok().map(|e| e * elem_fs)
    } else if t == "0" {
        Some(0.0)
    } else {
        t.parse::<f32>().ok()
    }
}

fn parse_blur_px(low: &str, elem_fs: f32) -> f32 {
    if low.trim() == "none" {
        return 0.0;
    }
    if let Some(idx) = low.find("blur(") {
        let rest = &low[idx + 5..];
        if let Some(end) = rest.find(')')
            && let Some(px) = parse_css_len_str(&rest[..end], elem_fs)
        {
            return px.clamp(0.0, 48.0);
        }
    }
    0.0
}


/// Splits a value at top-level whitespace, keeping `calc(a + b)` and the like whole.
fn split_top_level_ws(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        match c {
            '(' => {
                depth += 1;
                start.get_or_insert(i);
            }
            ')' => depth -= 1,
            c if c.is_whitespace() && depth <= 0 => {
                if let Some(st) = start.take() {
                    out.push(&text[st..i]);
                }
                continue;
            }
            _ => {
                start.get_or_insert(i);
            }
        }
    }
    if let Some(st) = start {
        out.push(&text[st..]);
    }
    out
}

/// A `<length-percentage>` position offset: `25%`, `10px`, `0`, `calc(50% - 4px)`,
/// `min(0%, 100%)`.
fn parse_pos_offset(tok: &str, elem_fs: f32) -> Option<PosCoord> {
    if let Some(p) = tok.strip_suffix('%').and_then(|s| s.parse::<f32>().ok()) {
        return Some(PosCoord::linear(p / 100.0, 0.0));
    }
    if tok == "0" {
        return Some(PosCoord::ZERO);
    }
    if let Some(open) = tok.find('(')
        && tok.ends_with(')')
    {
        let name = &tok[..open];
        if !matches!(name, "calc" | "min" | "max" | "clamp" | "-webkit-calc") {
            return None;
        }
        let name = if name == "-webkit-calc" { "calc" } else { name };
        let mut toks = nirvana_css::tokenizer::CssTokenizer::new(&tok[open + 1..tok.len() - 1]).tokenize_all();
        toks.pop();
        let node = nirvana_css::calc::parse_math_function(name, &toks)?;
        if !node.has_percent() {
            let px = node.eval(&calc_context(elem_fs, 0.0));
            return px.is_finite().then_some(PosCoord::linear(0.0, px));
        }
        let c = reduce_calc(&node, elem_fs)?;
        return Some(if c.op == CalcOp::Linear {
            PosCoord::linear(c.args[0].1 / 100.0, c.args[0].0)
        } else {
            PosCoord { pct: 0.0, px: 0.0, math: Some(c) }
        });
    }
    parse_css_len_str(tok, elem_fs).map(|px| PosCoord::linear(0.0, px))
}

/// `100% - offset`: an offset measured from the right or bottom edge.
fn from_far_edge(off: PosCoord) -> PosCoord {
    match off.math {
        None => PosCoord::linear(1.0 - off.pct, -off.px),
        Some(m) => {
            let mut out = m;
            let n = (m.len as usize).clamp(1, 3);
            for k in 0..n {
                out.args[k] = (-m.args[k].0, 100.0 - m.args[k].1);
            }
            out.op = match m.op {
                CalcOp::Min => CalcOp::Max,
                CalcOp::Max => CalcOp::Min,
                CalcOp::Linear => CalcOp::Linear,
                // -clamp(a, b, c) = clamp(-c, -b, -a)
                CalcOp::Clamp => {
                    out.args.swap(0, 2);
                    CalcOp::Clamp
                }
            };
            PosCoord { pct: 0.0, px: 0.0, math: Some(out) }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum PosKw {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

fn pos_keyword(tok: &str) -> Option<PosKw> {
    Some(match tok {
        "left" => PosKw::Left,
        "right" => PosKw::Right,
        "top" => PosKw::Top,
        "bottom" => PosKw::Bottom,
        "center" => PosKw::Center,
        _ => return None,
    })
}

fn keyword_coord(kw: PosKw) -> PosCoord {
    match kw {
        PosKw::Left | PosKw::Top => PosCoord::ZERO,
        PosKw::Center => PosCoord::CENTER,
        PosKw::Right | PosKw::Bottom => PosCoord::END,
    }
}

/// Parses one `<bg-position>` (CSS Backgrounds 3 §3.6): one to four values, with edge
/// keywords that may carry an offset (`right 25% bottom 10px`). Returns `None` when the
/// value is invalid.
fn parse_bg_position(low: &str, elem_fs: f32) -> Option<BackgroundPosition> {
    let tokens = split_top_level_ws(low.trim());
    let is_x = |k: PosKw| matches!(k, PosKw::Left | PosKw::Right);
    let is_y = |k: PosKw| matches!(k, PosKw::Top | PosKw::Bottom);
    match tokens.as_slice() {
        [] => None,
        [t] => {
            if let Some(k) = pos_keyword(t) {
                return Some(if is_y(k) {
                    BackgroundPosition { x: PosCoord::CENTER, y: keyword_coord(k) }
                } else {
                    BackgroundPosition { x: keyword_coord(k), y: PosCoord::CENTER }
                });
            }
            Some(BackgroundPosition { x: parse_pos_offset(t, elem_fs)?, y: PosCoord::CENTER })
        }
        [a, b] => {
            let (ka, kb) = (pos_keyword(a), pos_keyword(b));
            match (ka, kb) {
                (Some(ka), Some(kb)) => {
                    // Two keywords: either order, but not both on one axis.
                    if is_x(ka) && is_x(kb) || is_y(ka) && is_y(kb) {
                        return None;
                    }
                    if is_y(ka) || is_x(kb) {
                        Some(BackgroundPosition { x: keyword_coord(kb), y: keyword_coord(ka) })
                    } else {
                        Some(BackgroundPosition { x: keyword_coord(ka), y: keyword_coord(kb) })
                    }
                }
                // A length-percentage fixes the order: first is horizontal.
                (Some(ka), None) => {
                    if is_y(ka) {
                        return None;
                    }
                    Some(BackgroundPosition { x: keyword_coord(ka), y: parse_pos_offset(b, elem_fs)? })
                }
                (None, Some(kb)) => {
                    if is_x(kb) {
                        return None;
                    }
                    Some(BackgroundPosition { x: parse_pos_offset(a, elem_fs)?, y: keyword_coord(kb) })
                }
                (None, None) => Some(BackgroundPosition {
                    x: parse_pos_offset(a, elem_fs)?,
                    y: parse_pos_offset(b, elem_fs)?,
                }),
            }
        }
        _ if tokens.len() <= 4 => {
            // Groups of a keyword optionally followed by an offset.
            let mut groups: Vec<(PosKw, Option<PosCoord>)> = Vec::new();
            let mut i = 0;
            while i < tokens.len() {
                let k = pos_keyword(tokens[i])?;
                let off = match tokens.get(i + 1) {
                    Some(t) if pos_keyword(t).is_none() => {
                        if k == PosKw::Center {
                            return None;
                        }
                        i += 1;
                        Some(parse_pos_offset(t, elem_fs)?)
                    }
                    _ => None,
                };
                groups.push((k, off));
                i += 1;
            }
            if groups.len() != 2 {
                return None;
            }
            let (g0, g1) = (groups[0], groups[1]);
            // Put the horizontal group first; `center` takes whichever axis is left.
            let (gx, gy) = if is_y(g0.0) || is_x(g1.0) { (g1, g0) } else { (g0, g1) };
            if is_y(gx.0) || is_x(gy.0) {
                return None;
            }
            let coord = |(k, off): (PosKw, Option<PosCoord>)| match off {
                None => keyword_coord(k),
                Some(o) if matches!(k, PosKw::Right | PosKw::Bottom) => from_far_edge(o),
                Some(o) => o,
            };
            Some(BackgroundPosition { x: coord(gx), y: coord(gy) })
        }
        _ => None,
    }
}

fn parse_background_position(low: &str, elem_fs: f32) -> BackgroundPosition {
    parse_bg_position(low, elem_fs).unwrap_or_default()
}

fn parse_transform_2d(low: &str, elem_fs: f32) -> Transform2d {
    let mut t = Transform2d::default();
    let mut rest = low;
    while let Some(open) = rest.find('(') {
        let fname = rest[..open].split_whitespace().last().unwrap_or("").trim();
        let after = &rest[open + 1..];
        let Some(close) = after.find(')') else { break };
        let args_str = &after[..close];
        let args: Vec<&str> = args_str.split(',').map(|s| s.trim()).collect();
        match fname {
            "translate" | "translate3d" => {
                if let Some(x) = args.first().and_then(|a| parse_css_len_str(a, elem_fs)) {
                    t.tx += x;
                }
                if let Some(y) = args.get(1).and_then(|a| parse_css_len_str(a, elem_fs)) {
                    t.ty += y;
                }
            }
            "translatex" => {
                if let Some(x) = args.first().and_then(|a| parse_css_len_str(a, elem_fs)) {
                    t.tx += x;
                }
            }
            "translatey" => {
                if let Some(y) = args.first().and_then(|a| parse_css_len_str(a, elem_fs)) {
                    t.ty += y;
                }
            }
            "scale" => {
                if let Some(sx) = args.first().and_then(|a| a.parse::<f32>().ok()) {
                    let sy = args.get(1).and_then(|a| a.parse::<f32>().ok()).unwrap_or(sx);
                    t.scale_x *= sx.clamp(0.05, 4.0);
                    t.scale_y *= sy.clamp(0.05, 4.0);
                }
            }
            "scalex" => {
                if let Some(sx) = args.first().and_then(|a| a.parse::<f32>().ok()) {
                    t.scale_x *= sx.clamp(0.05, 4.0);
                }
            }
            "scaley" => {
                if let Some(sy) = args.first().and_then(|a| a.parse::<f32>().ok()) {
                    t.scale_y *= sy.clamp(0.05, 4.0);
                }
            }
            _ => {}
        }
        rest = &after[close + 1..];
    }
    t
}

/// Normalises one alignment value: drops the `safe` / `unsafe` overflow keyword (the
/// engine aligns the same either way) and reads `first baseline` / `last baseline` as
/// `baseline`.
fn is_safe_alignment(k: &str) -> bool {
    k.trim_start().get(..5).is_some_and(|p| p.eq_ignore_ascii_case("safe "))
}

fn align_keyword(low: &str) -> String {
    let t = low.trim();
    let t = t.strip_prefix("unsafe ").or_else(|| t.strip_prefix("safe ")).unwrap_or(t).trim();
    if t.ends_with("baseline") { "baseline".to_string() } else { t.to_string() }
}

/// Splits a `place-*` value into its two longhand values, keeping two-word values
/// (`safe center`, `last baseline`) together; one value sets both.
fn split_place_value(low: &str) -> (String, String) {
    let mut parts: Vec<String> = Vec::new();
    let mut pending = String::new();
    for tok in low.split_whitespace() {
        if matches!(tok, "safe" | "unsafe" | "first" | "last") {
            pending = format!("{tok} ");
            continue;
        }
        parts.push(align_keyword(&format!("{pending}{tok}")));
        pending.clear();
    }
    let first = parts.first().cloned().unwrap_or_default();
    let second = parts.get(1).cloned().unwrap_or_else(|| first.clone());
    (first, second)
}

fn parse_align_self(k: &str) -> AlignSelf {
    match k {
        "baseline" => AlignSelf::Start,
        "center" => AlignSelf::Center,
        "flex-end" | "end" | "right" | "self-end" => AlignSelf::End,
        "flex-start" | "start" | "left" | "self-start" => AlignSelf::Start,
        "stretch" => AlignSelf::Stretch,
        _ => AlignSelf::Auto,
    }
}

/// `align-items` values that place items at the cross start without stretching them
/// (`baseline` is treated as start: single-line items share a first baseline at the top).
fn is_align_start_keyword(low: &str) -> bool {
    matches!(low.rsplit(' ').next().unwrap_or(""), "flex-start" | "start" | "self-start")
        || low.ends_with("baseline")
}

fn set_align_content(computed: &mut ComputedValues, low: &str) {
    computed.align_content_center = low == "center" || low.ends_with(" center");
    computed.align_content_end = low == "flex-end" || low == "end";
    computed.align_content_start =
        low == "flex-start" || low == "start" || low.ends_with("baseline");
    computed.align_content_space_between = low == "space-between";
    computed.align_content_space_around = low == "space-around";
    computed.align_content_space_evenly = low == "space-evenly";
}

/// Parses a CSS colour written as text (used inside `filter: drop-shadow(...)`).
fn parse_color_text(t: &str) -> Option<nirvana_core::color::Rgba> {
    let decls = nirvana_css::parser::parse_inline_declarations(&format!("color:{t}"));
    match decls.first().map(|d| &d.value) {
        Some(PropertyValue::Color(c)) => Some(*c),
        _ => None,
    }
}

/// True when a kept-as-text value uses `sibling-index()` or `sibling-count()`.
fn uses_tree_counting(v: &PropertyValue) -> bool {
    match v {
        PropertyValue::Keyword(k) => {
            let low = k.to_ascii_lowercase();
            low.contains("sibling-index(") || low.contains("sibling-count(")
        }
        _ => false,
    }
}

/// 1-based position of the element among its parent's element children, and how many
/// element children the parent has (CSS Values 5 tree-counting functions).
fn sibling_position(dom: &DomTree, node_id: Id<Node>) -> (usize, usize) {
    let mut before = 0usize;
    let mut cursor = dom.get_node(node_id).and_then(|n| n.prev_sibling);
    while let Some(sib) = cursor {
        if dom.node_type(sib) == Some(NodeType::Element) {
            before += 1;
        }
        cursor = dom.get_node(sib).and_then(|n| n.prev_sibling);
    }
    let mut after = 0usize;
    let mut cursor = dom.get_node(node_id).and_then(|n| n.next_sibling);
    while let Some(sib) = cursor {
        if dom.node_type(sib) == Some(NodeType::Element) {
            after += 1;
        }
        cursor = dom.get_node(sib).and_then(|n| n.next_sibling);
    }
    (before + 1, before + after + 1)
}

/// Replaces `sibling-index()` and `sibling-count()` (any case, optional inner spaces)
/// with the numbers. Returns None when the text uses neither.
fn substitute_tree_counting(text: &str, index: usize, count: usize) -> Option<String> {
    let low = text.to_ascii_lowercase();
    if !low.contains("sibling-index(") && !low.contains("sibling-count(") {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let bytes = text.as_bytes();
    while i < text.len() {
        let rest = &low[i..];
        let hit = if rest.starts_with("sibling-index(") {
            Some(("sibling-index(".len(), index))
        } else if rest.starts_with("sibling-count(") {
            Some(("sibling-count(".len(), count))
        } else {
            None
        };
        if let Some((len, n)) = hit {
            let mut j = i + len;
            while j < text.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < text.len() && bytes[j] == b')' {
                out.push_str(&n.to_string());
                i = j + 1;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    Some(out)
}

/// Image URLs of every background layer beyond the first.
fn layer_urls(s: &ComputedValues) -> Vec<String> {
    let bg = s.bg.as_ref().map(|l| l.images.as_slice()).unwrap_or_default();
    let mask = s.mask.as_ref().map(|m| m.lists.images.as_slice()).unwrap_or_default();
    bg.iter()
        .chain(mask)
        .filter_map(|i| match i {
            crate::background::BgImage::Url(u) => Some(u.clone()),
            _ => None,
        })
        .collect()
}

/// The physical property for a logical side one (`margin-inline-start`,
/// `border-block-end-color` …).
pub fn logical_inline_side(name: &str, dir: Direction) -> Option<&'static str> {
    let rtl = dir == Direction::Rtl;
    let (start, end) = match name {
        "margin-inline-start" => ("margin-left", "margin-right"),
        "padding-inline-start" => ("padding-left", "padding-right"),
        "inset-inline-start" => ("left", "right"),
        "margin-inline-end" => ("margin-right", "margin-left"),
        "padding-inline-end" => ("padding-right", "padding-left"),
        "inset-inline-end" => ("right", "left"),
        "border-inline-start-width" => ("border-left-width", "border-right-width"),
        "border-inline-start-style" => ("border-left-style", "border-right-style"),
        "border-inline-start-color" => ("border-left-color", "border-right-color"),
        "border-inline-end-width" => ("border-right-width", "border-left-width"),
        "border-inline-end-style" => ("border-right-style", "border-left-style"),
        "border-inline-end-color" => ("border-right-color", "border-left-color"),
        // Layout is horizontal-only, so the block axis runs top to bottom.
        "border-block-start-width" => return Some("border-top-width"),
        "border-block-start-style" => return Some("border-top-style"),
        "border-block-start-color" => return Some("border-top-color"),
        "border-block-end-width" => return Some("border-bottom-width"),
        "border-block-end-style" => return Some("border-bottom-style"),
        "border-block-end-color" => return Some("border-bottom-color"),
        _ => return None,
    };
    Some(if rtl { end } else { start })
}

/// Chromium's values for the system colours that follow `color-scheme` (CSS Color 4
/// §6.2). Without them `dialog { background-color: Canvas }` from the UA sheet, and any
/// page that uses `Canvas` or `ButtonFace`, got a transparent background.
fn scheme_system_color(lower: &str, dark: bool) -> Option<Rgba> {
    let (light, dark_c) = match lower {
        "canvas" => ((255, 255, 255), (0x12, 0x12, 0x12)),
        "field" => ((255, 255, 255), (0x3b, 0x3b, 0x3b)),
        "canvastext" | "fieldtext" | "buttontext" => ((0, 0, 0), (255, 255, 255)),
        "buttonface" => ((0xef, 0xef, 0xef), (0x6b, 0x6b, 0x6b)),
        "buttonborder" => ((0x76, 0x76, 0x76), (0x85, 0x85, 0x85)),
        "linktext" => ((0, 0, 0xee), (0x9e, 0x9e, 0xff)),
        "visitedtext" => ((0x55, 0x1a, 0x8b), (0xd0, 0xad, 0xf0)),
        "activetext" => ((0xee, 0, 0), (0xff, 0x9e, 0x9e)),
        _ => return None,
    };
    let (r, g, b) = if dark { dark_c } else { light };
    Some(Rgba::new(r, g, b, 255))
}

#[cfg(test)]
mod substituted_declaration_cache_tests {
    use super::*;

    #[test]
    fn cached_parse_matches_a_fresh_parse_and_survives_a_full_cache() {
        let texts = [
            "box-shadow: 0 1px 2px rgba(0, 0, 0, 0.2)",
            "border: 1px solid #ccc",
            "margin: calc(4px + 1em) auto",
            "color: color-mix(in srgb, red 40%, blue)",
            "font: italic 700 14px/1.4 serif",
        ];
        for round in 0..3 {
            for t in texts {
                let cached = parse_substituted_declarations(t);
                assert_eq!(&cached[..], &nirvana_css::parse_inline_declarations(t)[..], "{t} (round {round})");
            }
        }
        // Fill the cache past its cap; every answer stays right after it starts over.
        for i in 0..SUBSTITUTED_DECLS_CAP + 10 {
            let t = format!("width: {i}px");
            assert_eq!(&parse_substituted_declarations(&t)[..], &nirvana_css::parse_inline_declarations(&t)[..]);
        }
        assert!(SUBSTITUTED_DECLS.with(|c| c.borrow().len()) <= SUBSTITUTED_DECLS_CAP);
        for t in texts {
            assert_eq!(&parse_substituted_declarations(t)[..], &nirvana_css::parse_inline_declarations(t)[..]);
        }
    }
}
