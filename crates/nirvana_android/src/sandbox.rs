//! Resource budgets, sandbox profiles, crash state, and telemetry for the engine.
//!
//! A profile fixes how much of a page the engine is willing to keep: DOM nodes,
//! stylesheets and their bytes, images and their bytes, layout boxes, and the script
//! deadline of a frame. When a cap is reached the engine *truncates* — it keeps the
//! prefix it already has, records a `budget_exhausted` reason, and renders the partial
//! page instead of hanging or being killed for memory.
//!
//! Fault containment lives here too: a per-tab panic counter, a crashed flag set by the
//! render watchdog, and the reduced limits applied once a tab has proven hostile.

use nirvana_dom::{DomTree, NodeId};
use nirvana_layout::box_type::LayoutBox;

/// How much of a page the engine keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxProfile {
    /// Balanced defaults for everyday browsing.
    #[default]
    Standard,
    /// Tighter caps for hostile or low-memory tabs.
    Strict,
}

impl SandboxProfile {
    /// Decodes a profile from its JNI integer (`0` = standard, `1` = strict).
    pub fn from_code(code: i32) -> Self {
        if code == 1 {
            SandboxProfile::Strict
        } else {
            SandboxProfile::Standard
        }
    }

    /// Encodes the profile for telemetry.
    pub fn code(self) -> i32 {
        match self {
            SandboxProfile::Standard => 0,
            SandboxProfile::Strict => 1,
        }
    }

    /// Returns the profile label used in telemetry.
    pub fn label(self) -> &'static str {
        match self {
            SandboxProfile::Standard => "standard",
            SandboxProfile::Strict => "strict",
        }
    }
}

/// The concrete caps of a profile.
#[derive(Debug, Clone, Copy)]
pub struct BudgetLimits {
    /// Maximum DOM nodes retained after parsing or script mutation.
    pub max_dom_nodes: usize,
    /// Maximum linked stylesheets fetched and kept.
    pub max_stylesheets: usize,
    /// Maximum `<style>` elements kept. CSS-in-JS libraries (Emotion, styled-components)
    /// add one per rule, so this is far above the linked cap; `max_stylesheet_bytes`
    /// still bounds their memory.
    pub max_style_elements: usize,
    /// Maximum total CSS bytes kept.
    pub max_stylesheet_bytes: usize,
    /// Maximum images fetched per document.
    pub max_images: usize,
    /// Maximum bytes of a single image response.
    pub max_image_bytes: usize,
    /// Maximum decoded image bytes retained (approx. `w * h * 4`).
    pub max_total_image_bytes: usize,
    /// Maximum layout boxes kept; the rest of the tree is cut away.
    pub max_layout_boxes: usize,
    /// Wall-clock budget for all scripts of one document load, in milliseconds.
    pub frame_script_deadline_ms: u64,
    /// Loop iterations granted to the frame script budget.
    pub frame_script_iterations: u64,
    /// Number of script executions allowed per document load.
    pub frame_scripts: u32,
    /// Deadline after which a `render()` is considered stalled and the tab crashed.
    pub render_watchdog_ms: u128,
}

impl BudgetLimits {
    /// Returns the limits of `profile`.
    pub fn for_profile(profile: SandboxProfile) -> Self {
        match profile {
            SandboxProfile::Standard => Self {
                max_dom_nodes: 2_500_000,
                max_stylesheets: 128,
                max_style_elements: 8_192,
                max_stylesheet_bytes: 4 * 1024 * 1024,
                // Decoded images are capped at 2048 px on the long side, so a page can hold
                // more of them; big hero photos (often 4-8 MB) still load.
                max_images: 120,
                max_image_bytes: 8 * 1024 * 1024,
                max_total_image_bytes: 48 * 1024 * 1024,
                max_layout_boxes: 400_000,
                frame_script_deadline_ms: 8_000,
                frame_script_iterations: 20_000_000,
                frame_scripts: 256,
                render_watchdog_ms: 6_000,
            },
            SandboxProfile::Strict => Self {
                max_dom_nodes: 20_000,
                max_stylesheets: 8,
                max_style_elements: 64,
                max_stylesheet_bytes: 256 * 1024,
                max_images: 30,
                max_image_bytes: 2 * 1024 * 1024,
                max_total_image_bytes: 8 * 1024 * 1024,
                max_layout_boxes: 60_000,
                frame_script_deadline_ms: 300,
                frame_script_iterations: 400_000,
                frame_scripts: 24,
                render_watchdog_ms: 1_500,
            },
        }
    }
}

/// A budget that has been hit during the current document load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetViolation {
    /// Stable reason label, e.g. `dom_nodes` or `images`.
    pub reason: &'static str,
    /// The cap that was reached.
    pub limit: usize,
    /// How many items were dropped or refused.
    pub dropped: usize,
}

/// Per-document budget bookkeeping.
#[derive(Debug, Clone)]
pub struct ResourceBudget {
    limits: BudgetLimits,
    violations: Vec<BudgetViolation>,
    stylesheet_bytes: usize,
    stylesheets: usize,
    style_elements: usize,
    images: usize,
    image_bytes: usize,
    truncated: bool,
}

impl Default for ResourceBudget {
    fn default() -> Self {
        Self::new(BudgetLimits::for_profile(SandboxProfile::Standard))
    }
}

impl ResourceBudget {
    /// Starts a budget from `limits`.
    pub fn new(limits: BudgetLimits) -> Self {
        Self {
            limits,
            violations: Vec::new(),
            stylesheet_bytes: 0,
            stylesheets: 0,
            style_elements: 0,
            images: 0,
            image_bytes: 0,
            truncated: false,
        }
    }

    /// Returns the active limits.
    pub fn limits(&self) -> &BudgetLimits {
        &self.limits
    }

    /// Returns whether anything was truncated in this document.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Returns the recorded violations.
    pub fn violations(&self) -> &[BudgetViolation] {
        &self.violations
    }

    /// Returns the violations as stable labels, for telemetry.
    pub fn reasons(&self) -> Vec<&'static str> {
        self.violations.iter().map(|v| v.reason).collect()
    }

    fn record(&mut self, reason: &'static str, limit: usize, dropped: usize) {
        if dropped > 0 {
            self.truncated = true;
            if let Some(existing) = self.violations.iter_mut().find(|v| v.reason == reason) {
                existing.dropped += dropped;
            } else {
                self.violations.push(BudgetViolation {
                    reason,
                    limit,
                    dropped,
                });
            }
        }
    }

    /// Accepts a stylesheet of `bytes` bytes, or reports it must be skipped.
    pub fn allow_stylesheet(&mut self, bytes: usize) -> bool {
        if self.stylesheets >= self.limits.max_stylesheets {
            self.record("stylesheets", self.limits.max_stylesheets, 1);
            return false;
        }
        if self.stylesheet_bytes + bytes > self.limits.max_stylesheet_bytes {
            self.record("stylesheet_bytes", self.limits.max_stylesheet_bytes, 1);
            return false;
        }
        self.stylesheets += 1;
        self.stylesheet_bytes += bytes;
        true
    }

    /// Accepts a `<style>` element of `bytes` bytes, or reports it must be skipped.
    pub fn allow_style_element(&mut self, bytes: usize) -> bool {
        if self.style_elements >= self.limits.max_style_elements {
            self.record("style_elements", self.limits.max_style_elements, 1);
            return false;
        }
        if self.stylesheet_bytes + bytes > self.limits.max_stylesheet_bytes {
            self.record("stylesheet_bytes", self.limits.max_stylesheet_bytes, 1);
            return false;
        }
        self.style_elements += 1;
        self.stylesheet_bytes += bytes;
        true
    }

    /// Accepts an image of `bytes` bytes, or reports it must be skipped.
    pub fn allow_image(&mut self, bytes: usize) -> bool {
        if self.images >= self.limits.max_images
            || bytes > self.limits.max_image_bytes
            || self.image_bytes + bytes > self.limits.max_total_image_bytes
        {
            let (reason, limit) = if self.images >= self.limits.max_images {
                ("images", self.limits.max_images)
            } else if bytes > self.limits.max_image_bytes {
                ("image_bytes", self.limits.max_image_bytes)
            } else {
                ("image_total_bytes", self.limits.max_total_image_bytes)
            };
            self.record(reason, limit, 1);
            return false;
        }
        self.images += 1;
        self.image_bytes += bytes;
        true
    }

    /// Restarts stylesheet accounting for a rebuild, keeping the violations already seen.
    ///
    /// `already_used` is the number of external sheets handed to this rebuild; inline sheet
    /// bytes are reset because the same inline blocks are re-parsed on every rebuild.
    pub fn reset_stylesheet_usage(&mut self, already_used: usize) {
        self.stylesheets = already_used;
        self.style_elements = 0;
        self.stylesheet_bytes = 0;
    }

    /// Records a DOM truncation of `dropped` nodes.
    pub fn record_dom_truncation(&mut self, dropped: usize) {
        self.record("dom_nodes", self.limits.max_dom_nodes, dropped);
    }

    /// Returns how many images were accepted by the current document budget.
    pub fn images(&self) -> usize {
        self.images
    }

    /// Returns how many stylesheets were accepted by the current document budget.
    pub fn stylesheets(&self) -> usize {
        self.stylesheets
    }

    /// Records `count` images refused because the image cap was reached.
    pub fn record_image_refusals(&mut self, count: usize) {
        self.record("images", self.limits.max_images, count);
    }

    /// Records `count` stylesheets refused because the stylesheet cap was reached.
    pub fn record_stylesheet_refusals(&mut self, count: usize) {
        self.record("stylesheets", self.limits.max_stylesheets, count);
    }

    /// Records a truncation that happened before the budget was created (e.g. during the
    /// off-thread prefetch) from its stable reason label.
    pub fn note_reason(&mut self, reason: &'static str) {
        let limit = match reason {
            "stylesheets" => self.limits.max_stylesheets,
            "stylesheet_bytes" => self.limits.max_stylesheet_bytes,
            "style_elements" => self.limits.max_style_elements,
            "images" => self.limits.max_images,
            "image_bytes" => self.limits.max_image_bytes,
            "image_total_bytes" => self.limits.max_total_image_bytes,
            "dom_nodes" => self.limits.max_dom_nodes,
            "layout_boxes" => self.limits.max_layout_boxes,
            _ => 0,
        };
        self.record(reason, limit, 1);
    }

    /// Records a layout truncation of `dropped` boxes.
    pub fn record_layout_truncation(&mut self, dropped: usize) {
        self.record("layout_boxes", self.limits.max_layout_boxes, dropped);
    }
}

/// Counts layout boxes below `root`, including `root`.
pub fn count_layout_boxes(root: &LayoutBox) -> usize {
    let mut count = 0;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        count += 1;
        for child in &node.children {
            stack.push(child);
        }
    }
    count
}

/// Truncates a layout tree in place so it holds at most `max_boxes` boxes.
///
/// Returns how many boxes were cut away. The kept prefix stays renderable, so the page
/// still paints partially instead of failing.
pub fn prune_layout_tree(root: &mut LayoutBox, max_boxes: usize) -> usize {
    let mut kept = 0usize;
    let mut dropped = 0usize;
    prune_layout_inner(root, max_boxes, &mut kept, &mut dropped);
    dropped
}

fn prune_layout_inner(
    node: &mut LayoutBox,
    max_boxes: usize,
    kept: &mut usize,
    dropped: &mut usize,
) {
    *kept += 1;
    let mut keep_children = 0usize;
    for child in node.children.iter_mut() {
        if *kept >= max_boxes {
            break;
        }
        prune_layout_inner(child, max_boxes, kept, dropped);
        keep_children += 1;
    }
    *dropped += node.children.len().saturating_sub(keep_children);
    node.children.truncate(keep_children);
}

/// Counts reachable nodes of a DOM tree below `root`, including `root`.
pub fn count_dom_nodes(dom: &DomTree, root: NodeId) -> usize {
    let mut count = 0;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        count += 1;
        for child in dom.children(node) {
            stack.push(child);
        }
    }
    count
}

/// Detaches DOM subtrees so at most `max_nodes` nodes stay reachable from the root.
///
/// Detached nodes remain in the arena (the layout/render passes only walk reachable
/// nodes), so this is cheap and safe on an already built tree. Returns how many nodes
/// became unreachable.
pub fn prune_dom_tree(dom: &mut DomTree, max_nodes: usize) -> usize {
    let before = count_dom_nodes(dom, dom.root_id());
    if before <= max_nodes {
        return 0;
    }

    let mut kept = 0usize;
    // Breadth-first: keep whole levels until one more level would overflow, then stop.
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(dom.root_id());
    while let Some(node) = queue.pop_front() {
        kept += 1;
        if kept >= max_nodes {
            break;
        }
        for child in dom.children(node) {
            if kept + queue.len() >= max_nodes {
                let _ = dom.detach_node(child);
                continue;
            }
            queue.push_back(child);
        }
    }

    before - count_dom_nodes(dom, dom.root_id())
}

/// Escapes `value` as a JSON string body (without surrounding quotes).
pub fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Builds an HTML error document for a crashed tab.
pub fn error_page_html(reason: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Page crashed</title></head>\
         <body style=\"margin:0;padding:24px;font-family:system-ui,sans-serif;background:#141413;color:#F4F1EA;\">\
         <h2 style=\"margin:0 0 12px;font-size:18px;\">This page ran into a problem</h2>\
         <p style=\"margin:0 0 8px;font-size:14px;color:#C9C4B8;\">The tab was isolated and stopped so the rest of the browser stays responsive. Reload to try again.</p>\
         <p style=\"margin:0;font-size:12px;color:#9A958A;\">Reason: {}</p></body></html>",
        escape_html(reason)
    )
}

/// Escapes the five HTML-significant characters.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}
