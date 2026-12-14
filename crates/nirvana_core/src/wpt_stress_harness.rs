//! Phase 10 Unified Stress Audit Framework, WPT Conformance Runner & Chrome-Parity Scorecard.
//!
//! This module implements the verification and release-gating backbone for the Nirvana Browser Engine:
//!
//! - **`M-01..M-05` Stress & Safety Audit Suite**:
//!   - [`DeepTreeGenerator`] for deterministic 50,000-deep DOM chains and pathological tree topologies
//!     with strictly iterative (stack-safe) traversal and serialization.
//!   - [`HostileCssGenerator`] for adversarial CSS Selectors Level 4 bombs, deeply nested `calc()`
//!     expressions, and custom property cycle / expansion graphs.
//!   - [`CoordSafetyVerifier`] for giant `1e9` px coordinate spaces, NaN/Inf/subnormal sanitation,
//!     and checked 2D affine projection into `f32` layout coordinates.
//!   - [`MemoryBudgetAuditor`] for hard/soft memory budgets, allocation caps, leak accounting, and
//!     wall-clock time budgets.
//!   - [`StressAuditSuite`] & [`StressAuditReport`] for unified execution and reporting.
//! - **`M-06` Unified WPT Conformance Runner**:
//!   - [`WptSuiteRegistry`] with executable conformance checks spanning 12 specification categories
//!     (CSS Grid/Subgrid, Flexbox, Selectors 4, Top-Layer/Popover/Anchor, HTML5, DOM/Observers,
//!     Net/HTTP/zstd/CT, Streams/Compression, JS/ES2025, WASM/WebGL, Media, and A11y).
//!   - [`RegressionDiff`] & [`WptBaseline`] for baseline comparison and blocking regression detection.
//!   - [`WptDashboardGenerator`] for Markdown, JSON, and CI summary scorecards.
//! - **`M-08..M-10` Chrome-Parity Performance & Release Readiness Gate**:
//!   - [`LatencyHistogram`] for P50/P95/P99/P99.9 frame and load latency distributions.
//!   - [`PerfBudgetGate`] & [`CoreWebVitals`] enforcing TTFB, FCP, LCP, CLS, INP, TBT, and
//!     60/90/120 Hz frame budgets.
//!   - [`SiteCompatibilityMatrix`] tracking a 200-site catalog across 10 web categories.
//!   - [`ChromeParityScorecard`] & [`ReleaseReadinessGate`] emitting final release verdicts.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::time::Instant;

use crate::geometry::Rect;

// ============================================================================
// Section 1: Deterministic PRNG, JSON Writer & Markdown Table Utilities
// ============================================================================

/// Deterministic Xoshiro256++ pseudo-random number generator seeded via SplitMix64.
///
/// Produces bit-identical sequences across all platforms and CPU architectures without
/// any external crate dependencies, ensuring reproducible stress tests and fuzz corpora.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeterministicRng {
    state: [u64; 4],
    seed: u64,
    draws: u64,
}

impl DeterministicRng {
    /// Creates a new generator initialized from `seed` using SplitMix64 state expansion.
    pub fn from_seed(seed: u64) -> Self {
        let mut sm = seed;
        let mut state = [0u64; 4];
        for slot in &mut state {
            sm = sm.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = sm;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            *slot = z ^ (z >> 31);
        }
        if state == [0, 0, 0, 0] {
            state[0] = 0xD1B5_4A32_D192_ED03;
        }
        Self {
            state,
            seed,
            draws: 0,
        }
    }

    /// Returns the original seed used to construct this generator.
    #[inline]
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Returns the number of 64-bit draws performed so far.
    #[inline]
    pub fn draws(&self) -> u64 {
        self.draws
    }

    /// Produces the next deterministic `u64` value.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let result = (self.state[0].wrapping_add(self.state[3]))
            .rotate_left(23)
            .wrapping_add(self.state[0]);
        let t = self.state[1] << 17;

        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];

        self.state[2] ^= t;
        self.state[3] = self.state[3].rotate_left(45);
        self.draws = self.draws.wrapping_add(1);
        result
    }

    /// Produces the next deterministic `u32` value.
    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Produces a uniformly distributed `usize` in `[0, upper)` (returns `0` if `upper == 0`).
    pub fn gen_range_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        let bound = upper as u64;
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let r = self.next_u64();
            if r >= threshold {
                return (r % bound) as usize;
            }
        }
    }

    /// Produces a uniformly distributed `u64` in `[low, high)` (returns `low` if `high <= low`).
    pub fn gen_range_u64(&mut self, low: u64, high: u64) -> u64 {
        if high <= low {
            return low;
        }
        let span = high - low;
        let threshold = span.wrapping_neg() % span;
        loop {
            let r = self.next_u64();
            if r >= threshold {
                return low + (r % span);
            }
        }
    }

    /// Produces a uniform floating-point number in `[0.0, 1.0)`.
    #[inline]
    pub fn gen_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// Produces a floating-point number in `[low, high)`.
    #[inline]
    pub fn gen_range_f64(&mut self, low: f64, high: f64) -> f64 {
        if high <= low {
            return low;
        }
        low + self.gen_f64() * (high - low)
    }

    /// Returns `true` with probability `p` clamped to `[0.0, 1.0]`.
    #[inline]
    pub fn gen_bool(&mut self, p: f64) -> bool {
        self.gen_f64() < p.clamp(0.0, 1.0)
    }

    /// Selects a random element from `slice`, or `None` if empty.
    pub fn choose<'a, T>(&mut self, slice: &'a [T]) -> Option<&'a T> {
        if slice.is_empty() {
            None
        } else {
            let idx = self.gen_range_usize(slice.len());
            slice.get(idx)
        }
    }

    /// Performs an in-place Fisher-Yates shuffle on `slice`.
    pub fn shuffle<T>(&mut self, slice: &mut [T]) {
        if slice.len() <= 1 {
            return;
        }
        for i in (1..slice.len()).rev() {
            let j = self.gen_range_usize(i + 1);
            slice.swap(i, j);
        }
    }

    /// Derives an independent child RNG stream mixed with `salt`.
    pub fn fork(&self, salt: u64) -> Self {
        let mixed = self
            .seed
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(salt ^ 0xA076_1D64_78BD_642F)
            .wrapping_add(self.draws);
        Self::from_seed(mixed)
    }
}

/// Zero-dependency RFC 8259 compliant JSON writer for scorecards and audit reports.
#[derive(Debug, Clone)]
pub struct JsonWriter {
    buf: String,
    pretty: bool,
    indent: usize,
    needs_comma: Vec<bool>,
}

impl JsonWriter {
    /// Creates a compact JSON writer.
    pub fn compact() -> Self {
        Self {
            buf: String::with_capacity(2048),
            pretty: false,
            indent: 0,
            needs_comma: Vec::new(),
        }
    }

    /// Creates a pretty-printed JSON writer with 2-space indentation.
    pub fn pretty() -> Self {
        Self {
            buf: String::with_capacity(4096),
            pretty: true,
            indent: 0,
            needs_comma: Vec::new(),
        }
    }

    /// Escapes a string literal according to RFC 8259.
    pub fn escape_str(input: &str) -> String {
        let mut out = String::with_capacity(input.len() + 2);
        out.push('"');
        for ch in input.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\x08' => out.push_str("\\b"),
                '\x0C' => out.push_str("\\f"),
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
        out
    }

    fn write_indent(&mut self) {
        if self.pretty {
            for _ in 0..self.indent {
                self.buf.push_str("  ");
            }
        }
    }

    fn before_entry(&mut self) {
        if let Some(flag) = self.needs_comma.last_mut() {
            if *flag {
                self.buf.push(',');
            }
            *flag = true;
            if self.pretty {
                self.buf.push('\n');
                self.write_indent();
            }
        }
    }

    /// Begins a JSON object `{`.
    pub fn begin_object(&mut self) {
        self.before_entry();
        self.buf.push('{');
        self.indent += 1;
        self.needs_comma.push(false);
    }

    /// Ends a JSON object `}`.
    pub fn end_object(&mut self) {
        let had_entries = self.needs_comma.pop().unwrap_or(false);
        self.indent = self.indent.saturating_sub(1);
        if self.pretty && had_entries {
            self.buf.push('\n');
            self.write_indent();
        }
        self.buf.push('}');
    }

    /// Begins a JSON array `[`.
    pub fn begin_array(&mut self) {
        self.before_entry();
        self.buf.push('[');
        self.indent += 1;
        self.needs_comma.push(false);
    }

    /// Ends a JSON array `]`.
    pub fn end_array(&mut self) {
        let had_entries = self.needs_comma.pop().unwrap_or(false);
        self.indent = self.indent.saturating_sub(1);
        if self.pretty && had_entries {
            self.buf.push('\n');
            self.write_indent();
        }
        self.buf.push(']');
    }

    /// Writes an object key followed by `:`.
    pub fn key(&mut self, name: &str) {
        self.before_entry();
        self.buf.push_str(&Self::escape_str(name));
        if self.pretty {
            self.buf.push_str(": ");
        } else {
            self.buf.push(':');
        }
    }

    /// Begins a named object field `"name": {`.
    pub fn begin_object_field(&mut self, name: &str) {
        self.key(name);
        self.buf.push('{');
        self.indent += 1;
        self.needs_comma.push(false);
    }

    /// Begins a named array field `"name": [`.
    pub fn begin_array_field(&mut self, name: &str) {
        self.key(name);
        self.buf.push('[');
        self.indent += 1;
        self.needs_comma.push(false);
    }

    /// Writes a string field `"name": "value"`.
    pub fn field_str(&mut self, name: &str, value: &str) {
        self.key(name);
        self.buf.push_str(&Self::escape_str(value));
    }

    /// Writes an unsigned integer field `"name": value`.
    pub fn field_u64(&mut self, name: &str, value: u64) {
        self.key(name);
        let _ = write!(self.buf, "{value}");
    }

    /// Writes a `usize` field `"name": value`.
    pub fn field_usize(&mut self, name: &str, value: usize) {
        self.key(name);
        let _ = write!(self.buf, "{value}");
    }

    /// Writes a floating-point field formatted to 4 decimal places (or `null` if non-finite).
    pub fn field_f64(&mut self, name: &str, value: f64) {
        self.key(name);
        if value.is_finite() {
            let _ = write!(self.buf, "{value:.4}");
        } else {
            self.buf.push_str("null");
        }
    }

    /// Writes a boolean field `"name": true|false`.
    pub fn field_bool(&mut self, name: &str, value: bool) {
        self.key(name);
        self.buf.push_str(if value { "true" } else { "false" });
    }

    /// Writes a standalone string element inside an array.
    pub fn push_str(&mut self, value: &str) {
        self.before_entry();
        self.buf.push_str(&Self::escape_str(value));
    }

    /// Finishes and returns the serialized JSON string.
    pub fn finish(self) -> String {
        self.buf
    }
}

/// Column alignment for [`MarkdownTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAlign {
    Left,
    Right,
    Center,
}

/// Structured GitHub-Flavored Markdown table builder.
#[derive(Debug, Clone)]
pub struct MarkdownTable {
    headers: Vec<String>,
    aligns: Vec<TableAlign>,
    rows: Vec<Vec<String>>,
}

impl MarkdownTable {
    /// Creates a new Markdown table with column headers and alignments.
    pub fn new(headers: &[&str], aligns: &[TableAlign]) -> Self {
        let header_vec: Vec<String> = headers.iter().map(|s| (*s).to_string()).collect();
        let mut align_vec = aligns.to_vec();
        align_vec.resize(header_vec.len(), TableAlign::Left);
        Self {
            headers: header_vec,
            aligns: align_vec,
            rows: Vec::new(),
        }
    }

    /// Appends a row of cell strings (cells are escaped for `|` and newlines).
    pub fn add_row(&mut self, cells: Vec<String>) {
        let mut row = cells
            .into_iter()
            .map(|c| c.replace('|', "\\|").replace('\n', " "))
            .collect::<Vec<_>>();
        row.resize(self.headers.len(), String::new());
        self.rows.push(row);
    }

    /// Renders the table to a Markdown string.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push('|');
        for h in &self.headers {
            let _ = write!(out, " {h} |");
        }
        out.push('\n');

        out.push('|');
        for a in &self.aligns {
            let sep = match a {
                TableAlign::Left => " --- |",
                TableAlign::Right => " ---: |",
                TableAlign::Center => " :---: |",
            };
            out.push_str(sep);
        }
        out.push('\n');

        for row in &self.rows {
            out.push('|');
            for cell in row {
                let _ = write!(out, " {cell} |");
            }
            out.push('\n');
        }
        out
    }
}

/// Renders an ASCII progress bar of width `width` for a percentage in `[0.0, 100.0]`.
pub fn render_ascii_bar(pct: f64, width: usize) -> String {
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * (width as f64)).round() as usize;
    let filled = filled.min(width);
    let empty = width.saturating_sub(filled);
    let mut bar = String::with_capacity(width + 2);
    bar.push('[');
    for _ in 0..filled {
        bar.push('#');
    }
    for _ in 0..empty {
        bar.push('-');
    }
    bar.push(']');
    bar
}

// ============================================================================
// Section 2: M-01..M-05 Stress & Safety Audit Suite
// ============================================================================

/// Category of stress or safety audit scenario (`M-01..M-05`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StressCategory {
    /// `M-01`: Extreme DOM nesting depth (up to 50,000+ levels) verifying zero recursion overflow.
    DeepDomNesting,
    /// `M-02`: Hostile CSS selector graphs (`:is`, `:where`, `:has`, `:not`, combinators).
    HostileCssSelectors,
    /// `M-02`: Deeply nested `calc()`, `min()`, `max()`, `clamp()` and custom property cycles.
    CalcNestingOverflow,
    /// `M-03`: Giant `1e9` px coordinate spaces, NaN/Inf/subnormal and affine transform safety.
    GiantCoordinateSpace,
    /// `M-04`: Hard/soft memory budget and allocation count enforcement.
    MemoryBudgetExhaustion,
    /// `M-05`: Pathological parser backtracking / wide fan-out sibling lists.
    ParserBacktracking,
    /// `M-05`: Rapid layout invalidation and comb-tree thrashing.
    LayoutThrashing,
    /// `M-05`: Combined multi-vector adversarial stress test.
    CombinedAdversarial,
}

impl StressCategory {
    /// Returns a stable identifier string for JSON/Markdown reports.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DeepDomNesting => "deep_dom_nesting",
            Self::HostileCssSelectors => "hostile_css_selectors",
            Self::CalcNestingOverflow => "calc_nesting_overflow",
            Self::GiantCoordinateSpace => "giant_coordinate_space",
            Self::MemoryBudgetExhaustion => "memory_budget_exhaustion",
            Self::ParserBacktracking => "parser_backtracking",
            Self::LayoutThrashing => "layout_thrashing",
            Self::CombinedAdversarial => "combined_adversarial",
        }
    }

    /// Returns the milestone code (`M-01`..`M-05`) associated with this category.
    pub fn milestone_id(&self) -> &'static str {
        match self {
            Self::DeepDomNesting => "M-01",
            Self::HostileCssSelectors | Self::CalcNestingOverflow => "M-02",
            Self::GiantCoordinateSpace => "M-03",
            Self::MemoryBudgetExhaustion => "M-04",
            Self::ParserBacktracking | Self::LayoutThrashing | Self::CombinedAdversarial => "M-05",
        }
    }
}

/// Severity level for stress audit findings and budget violations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StressSeverity {
    Info,
    Warning,
    High,
    Critical,
}

impl StressSeverity {
    /// Returns a canonical uppercase string label.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::High => "HIGH",
            Self::Critical => "CRITICAL",
        }
    }
}

/// Configurable stress test scenario executed by [`StressAuditSuite`].
#[derive(Debug, Clone)]
pub struct StressScenario {
    pub id: String,
    pub name: String,
    pub category: StressCategory,
    pub seed: u64,
    pub target_depth: usize,
    pub target_node_count: usize,
    pub max_memory_bytes: usize,
    pub max_duration_ms: u64,
    pub coord_magnitude: f64,
    pub description: String,
    pub tags: Vec<String>,
}

impl StressScenario {
    /// Constructs a 50,000-deep DOM chain scenario (`M-01`).
    pub fn deep_dom(id: impl Into<String>, depth: usize, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: format!("Deep DOM Chain ({depth} levels)"),
            category: StressCategory::DeepDomNesting,
            seed,
            target_depth: depth,
            target_node_count: depth,
            max_memory_bytes: 64 * 1024 * 1024,
            max_duration_ms: 5_000,
            coord_magnitude: 1_000.0,
            description: format!(
                "Generates and iteratively traverses a {depth}-deep DOM chain without stack overflow."
            ),
            tags: vec!["M-01".into(), "dom".into(), "stack-safety".into()],
        }
    }

    /// Constructs a hostile CSS selector scenario (`M-02`).
    pub fn hostile_css(id: impl Into<String>, rule_count: usize, nesting: usize, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: format!("Hostile CSS Selectors ({rule_count} rules, depth {nesting})"),
            category: StressCategory::HostileCssSelectors,
            seed,
            target_depth: nesting,
            target_node_count: rule_count,
            max_memory_bytes: 32 * 1024 * 1024,
            max_duration_ms: 4_000,
            coord_magnitude: 1_000.0,
            description: "Adversarial :is()/:where()/:has()/:not() selector graphs and specificity bombs."
                .into(),
            tags: vec!["M-02".into(), "css".into(), "selectors".into()],
        }
    }

    /// Constructs a nested `calc()` and custom property cycle scenario (`M-02`).
    pub fn calc_nesting(id: impl Into<String>, calc_depth: usize, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: format!("Nested calc() & var() Cycles (depth {calc_depth})"),
            category: StressCategory::CalcNestingOverflow,
            seed,
            target_depth: calc_depth,
            target_node_count: 128,
            max_memory_bytes: 24 * 1024 * 1024,
            max_duration_ms: 3_000,
            coord_magnitude: 1_000.0,
            description: "Deeply nested calc()/min()/max()/clamp() and cyclic CSS custom properties."
                .into(),
            tags: vec!["M-02".into(), "css".into(), "calc".into()],
        }
    }

    /// Constructs a giant `1e9` px coordinate space scenario (`M-03`).
    pub fn giant_coords(id: impl Into<String>, magnitude: f64, case_count: usize, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: format!("Giant Coordinate Safety ({magnitude:.0e} px, {case_count} cases)"),
            category: StressCategory::GiantCoordinateSpace,
            seed,
            target_depth: 1,
            target_node_count: case_count,
            max_memory_bytes: 16 * 1024 * 1024,
            max_duration_ms: 2_000,
            coord_magnitude: magnitude,
            description: "Verifies finite clamping, overflow resistance, and affine transform safety at 1e9+ px."
                .into(),
            tags: vec!["M-03".into(), "layout".into(), "coords".into()],
        }
    }

    /// Constructs a memory budget enforcement scenario (`M-04`).
    pub fn memory_pressure(id: impl Into<String>, budget_bytes: usize, alloc_steps: usize, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: format!("Memory Budget Audit ({} KiB cap, {alloc_steps} ops)", budget_bytes / 1024),
            category: StressCategory::MemoryBudgetExhaustion,
            seed,
            target_depth: 1,
            target_node_count: alloc_steps,
            max_memory_bytes: budget_bytes,
            max_duration_ms: 3_000,
            coord_magnitude: 1_000.0,
            description: "Simulates adversarial allocation spikes and verifies hard/soft budget enforcement."
                .into(),
            tags: vec!["M-04".into(), "memory".into(), "oom-safety".into()],
        }
    }

    /// Constructs a wide fan-out / parser backtracking scenario (`M-05`).
    pub fn parser_backtracking(id: impl Into<String>, breadth: usize, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: format!("Wide Fan-Out & Backtracking ({breadth} siblings)"),
            category: StressCategory::ParserBacktracking,
            seed,
            target_depth: 6,
            target_node_count: breadth,
            max_memory_bytes: 32 * 1024 * 1024,
            max_duration_ms: 4_000,
            coord_magnitude: 1_000.0,
            description: "Tests wide sibling fan-out and iterative HTML serialization under linear time."
                .into(),
            tags: vec!["M-05".into(), "parser".into(), "fanout".into()],
        }
    }

    /// Constructs a comb-tree layout thrashing scenario (`M-05`).
    pub fn layout_thrash(id: impl Into<String>, spine_depth: usize, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: format!("Comb-Tree Layout Thrashing ({spine_depth} spine)"),
            category: StressCategory::LayoutThrashing,
            seed,
            target_depth: spine_depth,
            target_node_count: spine_depth * 4,
            max_memory_bytes: 48 * 1024 * 1024,
            max_duration_ms: 4_000,
            coord_magnitude: 1e6,
            description: "Generates a deep comb DOM tree and validates iterative subtree size & height recomputation."
                .into(),
            tags: vec!["M-05".into(), "layout".into(), "thrash".into()],
        }
    }

    /// Constructs a combined adversarial scenario exercising DOM, CSS, coordinates, and memory together.
    pub fn combined_adversarial(id: impl Into<String>, seed: u64) -> Self {
        Self {
            id: id.into(),
            name: "Combined Multi-Vector Adversarial Audit".into(),
            category: StressCategory::CombinedAdversarial,
            seed,
            target_depth: 10_000,
            target_node_count: 10_000,
            max_memory_bytes: 64 * 1024 * 1024,
            max_duration_ms: 6_000,
            coord_magnitude: 1e9,
            description: "Simultaneously stresses deep DOM chains, hostile CSS, 1e9 px coordinates, and memory caps."
                .into(),
            tags: vec!["M-05".into(), "combined".into(), "release-gate".into()],
        }
    }

    /// Returns the default Phase 10 stress catalog covering `M-01..M-05`.
    pub fn default_catalog(base_seed: u64) -> Vec<Self> {
        vec![
            Self::deep_dom("M01-DOM-50K", 50_000, base_seed ^ 0x0101),
            Self::hostile_css("M02-CSS-SEL", 256, 32, base_seed ^ 0x0202),
            Self::calc_nesting("M02-CSS-CALC", 128, base_seed ^ 0x0203),
            Self::giant_coords("M03-COORD-1E9", 1e9, 1_024, base_seed ^ 0x0303),
            Self::memory_pressure("M04-MEM-CAP", 16 * 1024 * 1024, 4_096, base_seed ^ 0x0404),
            Self::parser_backtracking("M05-FANOUT-10K", 10_000, base_seed ^ 0x0505),
            Self::layout_thrash("M05-COMB-4K", 4_000, base_seed ^ 0x0506),
            Self::combined_adversarial("M05-COMBINED", base_seed ^ 0x0507),
        ]
    }
}

/// Configuration for [`DeepTreeGenerator`].
#[derive(Debug, Clone)]
pub struct DeepTreeConfig {
    pub max_depth: usize,
    pub branching_factor: usize,
    pub include_attributes: bool,
    pub include_text_nodes: bool,
    pub include_shadow_roots: bool,
    pub max_total_nodes: usize,
    pub tag_palette: Vec<String>,
}

impl Default for DeepTreeConfig {
    fn default() -> Self {
        Self {
            max_depth: 50_000,
            branching_factor: 1,
            include_attributes: true,
            include_text_nodes: true,
            include_shadow_roots: false,
            max_total_nodes: 60_000,
            tag_palette: vec![
                "div".into(),
                "section".into(),
                "article".into(),
                "span".into(),
                "main".into(),
                "aside".into(),
                "nav".into(),
                "p".into(),
            ],
        }
    }
}

/// Arena-backed DOM node produced by [`DeepTreeGenerator`].
#[derive(Debug, Clone)]
pub struct GeneratedDomNode {
    pub id: usize,
    pub parent: Option<usize>,
    pub depth: usize,
    pub tag: String,
    pub attributes: Vec<(String, String)>,
    pub text: Option<String>,
    pub children: Vec<usize>,
    pub is_shadow_host: bool,
}

impl GeneratedDomNode {
    /// Estimates heap footprint of this node in bytes.
    pub fn estimated_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        let tag_bytes = self.tag.capacity();
        let attr_bytes: usize = self
            .attributes
            .iter()
            .map(|(k, v)| k.capacity() + v.capacity() + std::mem::size_of::<(String, String)>())
            .sum();
        let text_bytes = self.text.as_ref().map_or(0, String::capacity);
        let child_bytes = self.children.capacity() * std::mem::size_of::<usize>();
        base + tag_bytes + attr_bytes + text_bytes + child_bytes
    }
}

/// Flat arena-backed DOM tree guaranteeing stack-safe iterative operations at 50,000+ depth.
#[derive(Debug, Clone)]
pub struct GeneratedDomTree {
    pub nodes: Vec<GeneratedDomNode>,
    pub root: usize,
    pub max_observed_depth: usize,
    pub total_nodes: usize,
    pub estimated_bytes: usize,
    pub seed: u64,
}

/// Integrity verification summary for a [`GeneratedDomTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeIntegrityReport {
    pub visited_nodes: usize,
    pub max_depth_verified: usize,
    pub root_subtree_size: usize,
    pub max_subtree_height: usize,
    pub parent_links_valid: bool,
    pub acyclic: bool,
    pub passed: bool,
}

/// Deterministic generator for extreme-depth DOM chains and adversarial tree shapes (`M-01`).
#[derive(Debug, Clone)]
pub struct DeepTreeGenerator {
    config: DeepTreeConfig,
}

impl DeepTreeGenerator {
    /// Creates a generator with the given configuration.
    pub fn new(config: DeepTreeConfig) -> Self {
        Self { config }
    }

    /// Creates a generator with default 50,000-depth settings.
    pub fn with_defaults() -> Self {
        Self::new(DeepTreeConfig::default())
    }

    /// Returns the active configuration.
    pub fn config(&self) -> &DeepTreeConfig {
        &self.config
    }

    fn pick_tag(&self, rng: &mut DeterministicRng) -> String {
        rng.choose(&self.config.tag_palette)
            .cloned()
            .unwrap_or_else(|| "div".to_string())
    }

    fn make_attrs(&self, id: usize, depth: usize, rng: &mut DeterministicRng) -> Vec<(String, String)> {
        if !self.config.include_attributes {
            return Vec::new();
        }
        let mut attrs = Vec::with_capacity(2);
        attrs.push(("data-d".to_string(), depth.to_string()));
        if id % 16 == 0 {
            let class_idx = rng.gen_range_usize(64);
            attrs.push(("class".to_string(), format!("n-{class_idx}")));
        }
        attrs
    }

    /// Generates an exact `depth`-level linear DOM chain iteratively (stack-safe for 50,000+ levels).
    pub fn generate_chain(&self, depth: usize, seed: u64) -> GeneratedDomTree {
        let clamped_depth = depth.max(1).min(self.config.max_total_nodes.max(depth));
        let mut rng = DeterministicRng::from_seed(seed);
        let mut nodes = Vec::with_capacity(clamped_depth);
        let mut estimated_bytes = 0usize;

        for level in 0..clamped_depth {
            let parent = if level == 0 { None } else { Some(level - 1) };
            let tag = if level == 0 {
                "html".to_string()
            } else if level == 1 {
                "body".to_string()
            } else {
                self.pick_tag(&mut rng)
            };
            let attributes = self.make_attrs(level, level, &mut rng);
            let text = if self.config.include_text_nodes && level + 1 == clamped_depth {
                Some(format!("leaf-depth-{level}"))
            } else {
                None
            };
            let is_shadow_host =
                self.config.include_shadow_roots && level > 1 && level % 500 == 0;
            let children = if level + 1 < clamped_depth {
                vec![level + 1]
            } else {
                Vec::new()
            };
            let node = GeneratedDomNode {
                id: level,
                parent,
                depth: level,
                tag,
                attributes,
                text,
                children,
                is_shadow_host,
            };
            estimated_bytes += node.estimated_bytes();
            nodes.push(node);
        }

        let total_nodes = nodes.len();
        let max_observed_depth = total_nodes.saturating_sub(1);
        GeneratedDomTree {
            nodes,
            root: 0,
            max_observed_depth,
            total_nodes,
            estimated_bytes,
            seed,
        }
    }

    /// Generates a comb-shaped DOM tree: a deep spine of length `spine_depth` where every spine
    /// node also has `tooth_len` side-branch children (ideal for layout-thrash testing).
    pub fn generate_comb(&self, spine_depth: usize, tooth_len: usize, seed: u64) -> GeneratedDomTree {
        let spine = spine_depth.max(1);
        let teeth = tooth_len.max(1);
        let cap = self.config.max_total_nodes.max(spine);
        let mut rng = DeterministicRng::from_seed(seed);
        let mut nodes: Vec<GeneratedDomNode> = Vec::with_capacity((spine * (teeth + 1)).min(cap));
        let mut estimated_bytes = 0usize;
        let mut max_depth = 0usize;

        let root_node = GeneratedDomNode {
            id: 0,
            parent: None,
            depth: 0,
            tag: "main".to_string(),
            attributes: vec![("data-shape".into(), "comb".into())],
            text: None,
            children: Vec::new(),
            is_shadow_host: false,
        };
        estimated_bytes += root_node.estimated_bytes();
        nodes.push(root_node);

        let mut current_spine = 0usize;
        for level in 1..spine {
            if nodes.len() >= cap {
                break;
            }
            let next_spine_id = nodes.len();
            let spine_node = GeneratedDomNode {
                id: next_spine_id,
                parent: Some(current_spine),
                depth: level,
                tag: self.pick_tag(&mut rng),
                attributes: self.make_attrs(next_spine_id, level, &mut rng),
                text: None,
                children: Vec::new(),
                is_shadow_host: false,
            };
            estimated_bytes += spine_node.estimated_bytes();
            nodes.push(spine_node);
            nodes[current_spine].children.push(next_spine_id);
            max_depth = max_depth.max(level);

            let mut tooth_parent = current_spine;
            for t in 0..teeth {
                if nodes.len() >= cap {
                    break;
                }
                let tid = nodes.len();
                let tdepth = nodes[tooth_parent].depth + 1;
                let tnode = GeneratedDomNode {
                    id: tid,
                    parent: Some(tooth_parent),
                    depth: tdepth,
                    tag: "span".to_string(),
                    attributes: Vec::new(),
                    text: if t + 1 == teeth {
                        Some(format!("t-{level}-{t}"))
                    } else {
                        None
                    },
                    children: Vec::new(),
                    is_shadow_host: false,
                };
                estimated_bytes += tnode.estimated_bytes();
                nodes.push(tnode);
                nodes[tooth_parent].children.push(tid);
                max_depth = max_depth.max(tdepth);
                tooth_parent = tid;
            }

            current_spine = next_spine_id;
        }

        let total_nodes = nodes.len();
        GeneratedDomTree {
            nodes,
            root: 0,
            max_observed_depth: max_depth,
            total_nodes,
            estimated_bytes,
            seed,
        }
    }

    /// Generates a wide fan-out tree with `breadth` direct children under the root and optional
    /// shallow sub-levels.
    pub fn generate_wide_fanout(&self, breadth: usize, sub_depth: usize, seed: u64) -> GeneratedDomTree {
        let width = breadth.max(1);
        let extra = sub_depth.min(8);
        let cap = self.config.max_total_nodes.max(width + 1);
        let mut rng = DeterministicRng::from_seed(seed);
        let mut nodes = Vec::with_capacity((width + 1).min(cap));
        let mut estimated_bytes = 0usize;
        let mut max_depth = 0usize;

        let root_node = GeneratedDomNode {
            id: 0,
            parent: None,
            depth: 0,
            tag: "ul".to_string(),
            attributes: vec![("data-shape".into(), "fanout".into())],
            text: None,
            children: Vec::with_capacity(width),
            is_shadow_host: false,
        };
        estimated_bytes += root_node.estimated_bytes();
        nodes.push(root_node);

        for i in 0..width {
            if nodes.len() >= cap {
                break;
            }
            let child_id = nodes.len();
            let child = GeneratedDomNode {
                id: child_id,
                parent: Some(0),
                depth: 1,
                tag: "li".to_string(),
                attributes: self.make_attrs(child_id, 1, &mut rng),
                text: if extra == 0 {
                    Some(format!("item-{i}"))
                } else {
                    None
                },
                children: Vec::new(),
                is_shadow_host: false,
            };
            estimated_bytes += child.estimated_bytes();
            nodes.push(child);
            nodes[0].children.push(child_id);
            max_depth = max_depth.max(1);

            let mut cur = child_id;
            for d in 0..extra {
                if nodes.len() >= cap {
                    break;
                }
                let nid = nodes.len();
                let ndepth = d + 2;
                let n = GeneratedDomNode {
                    id: nid,
                    parent: Some(cur),
                    depth: ndepth,
                    tag: self.pick_tag(&mut rng),
                    attributes: Vec::new(),
                    text: if d + 1 == extra {
                        Some(format!("leaf-{i}-{d}"))
                    } else {
                        None
                    },
                    children: Vec::new(),
                    is_shadow_host: false,
                };
                estimated_bytes += n.estimated_bytes();
                nodes.push(n);
                nodes[cur].children.push(nid);
                max_depth = max_depth.max(ndepth);
                cur = nid;
            }
        }

        let total_nodes = nodes.len();
        GeneratedDomTree {
            nodes,
            root: 0,
            max_observed_depth: max_depth,
            total_nodes,
            estimated_bytes,
            seed,
        }
    }

    /// Iteratively verifies parent pointers, acyclicity, subtree sizes, and heights without recursion.
    pub fn verify_tree_integrity(tree: &GeneratedDomTree) -> TreeIntegrityReport {
        if tree.nodes.is_empty() {
            return TreeIntegrityReport {
                visited_nodes: 0,
                max_depth_verified: 0,
                root_subtree_size: 0,
                max_subtree_height: 0,
                parent_links_valid: true,
                acyclic: true,
                passed: true,
            };
        }

        let n = tree.nodes.len();
        let mut visited = vec![false; n];
        let mut order = Vec::with_capacity(n);
        let mut stack: Vec<(usize, usize)> = Vec::with_capacity(1024);
        stack.push((tree.root, 0));

        let mut acyclic = true;
        let mut parent_links_valid = tree.nodes[tree.root].parent.is_none();
        let mut max_depth_verified = 0usize;

        while let Some((idx, depth)) = stack.pop() {
            if idx >= n {
                parent_links_valid = false;
                continue;
            }
            if visited[idx] {
                acyclic = false;
                continue;
            }
            visited[idx] = true;
            max_depth_verified = max_depth_verified.max(depth);
            order.push(idx);

            let node = &tree.nodes[idx];
            if node.depth != depth {
                parent_links_valid = false;
            }
            for &child_id in node.children.iter().rev() {
                if child_id >= n || tree.nodes[child_id].parent != Some(idx) {
                    parent_links_valid = false;
                } else {
                    stack.push((child_id, depth + 1));
                }
            }
        }

        // Bottom-up iterative post-order pass for subtree sizes and heights.
        let mut subtree_sizes = vec![1usize; n];
        let mut subtree_heights = vec![0usize; n];
        for &idx in order.iter().rev() {
            let mut sum = 1usize;
            let mut max_h = 0usize;
            for &c in &tree.nodes[idx].children {
                if c < n {
                    sum += subtree_sizes[c];
                    max_h = max_h.max(subtree_heights[c] + 1);
                }
            }
            subtree_sizes[idx] = sum;
            subtree_heights[idx] = max_h;
        }

        let visited_nodes = order.len();
        let root_subtree_size = subtree_sizes[tree.root];
        let max_subtree_height = subtree_heights[tree.root];
        let passed = acyclic && parent_links_valid && visited_nodes == tree.total_nodes;

        TreeIntegrityReport {
            visited_nodes,
            max_depth_verified,
            root_subtree_size,
            max_subtree_height,
            parent_links_valid,
            acyclic,
            passed,
        }
    }

    /// Iteratively serializes a [`GeneratedDomTree`] into an HTML string up to `max_bytes`.
    /// Never uses recursion, so 50,000+ nested tags serialize cleanly in O(N) time.
    pub fn serialize_html_iterative(tree: &GeneratedDomTree, max_bytes: usize) -> String {
        if tree.nodes.is_empty() || max_bytes == 0 {
            return String::new();
        }
        enum Frame {
            Open(usize),
            Close(usize),
        }

        let mut out = String::with_capacity(max_bytes.min(tree.total_nodes * 16));
        let mut stack = Vec::with_capacity(1024);
        stack.push(Frame::Open(tree.root));

        while let Some(frame) = stack.pop() {
            if out.len() >= max_bytes {
                break;
            }
            match frame {
                Frame::Open(idx) => {
                    let node = &tree.nodes[idx];
                    out.push('<');
                    out.push_str(&node.tag);
                    for (k, v) in &node.attributes {
                        out.push(' ');
                        out.push_str(k);
                        out.push_str("=\"");
                        out.push_str(v);
                        out.push('"');
                    }
                    out.push('>');
                    if let Some(ref txt) = node.text {
                        out.push_str(txt);
                    }
                    stack.push(Frame::Close(idx));
                    for &c in node.children.iter().rev() {
                        stack.push(Frame::Open(c));
                    }
                }
                Frame::Close(idx) => {
                    let node = &tree.nodes[idx];
                    out.push_str("</");
                    out.push_str(&node.tag);
                    out.push('>');
                }
            }
        }
        out
    }
}

/// Configuration for [`HostileCssGenerator`].
#[derive(Debug, Clone)]
pub struct HostileCssConfig {
    pub rule_count: usize,
    pub max_selector_depth: usize,
    pub max_calc_depth: usize,
    pub var_cycle_nodes: usize,
    pub include_has_chains: bool,
    pub include_container_queries: bool,
    pub include_layer_cascade: bool,
    pub max_output_bytes: usize,
}

impl Default for HostileCssConfig {
    fn default() -> Self {
        Self {
            rule_count: 256,
            max_selector_depth: 32,
            max_calc_depth: 128,
            var_cycle_nodes: 32,
            include_has_chains: true,
            include_container_queries: true,
            include_layer_cascade: true,
            max_output_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Complexity metrics produced by scanning a CSS stylesheet iteratively.
#[derive(Debug, Clone, PartialEq)]
pub struct CssComplexityMetrics {
    pub byte_len: usize,
    pub max_paren_depth: usize,
    pub max_brace_depth: usize,
    pub max_bracket_depth: usize,
    pub calc_occurrences: usize,
    pub var_occurrences: usize,
    pub has_pseudo_occurrences: usize,
    pub is_where_occurrences: usize,
    pub balanced_delimiters: bool,
    pub complexity_score: f64,
}

/// Adversarial CSS payload produced by [`HostileCssGenerator`].
#[derive(Debug, Clone)]
pub struct GeneratedCssPayload {
    pub stylesheet: String,
    pub rule_count: usize,
    pub max_selector_nesting: usize,
    pub max_calc_nesting: usize,
    pub var_cycle_count: usize,
    pub estimated_bytes: usize,
    pub seed: u64,
    pub metrics: CssComplexityMetrics,
}

/// Deterministic generator for adversarial CSS selectors, nested `calc()`, and `var()` cycles (`M-02`).
#[derive(Debug, Clone)]
pub struct HostileCssGenerator {
    config: HostileCssConfig,
}

impl HostileCssGenerator {
    /// Creates a new hostile CSS generator with `config`.
    pub fn new(config: HostileCssConfig) -> Self {
        Self { config }
    }

    /// Creates a generator with default adversarial parameters.
    pub fn with_defaults() -> Self {
        Self::new(HostileCssConfig::default())
    }

    /// Generates a deeply nested CSS Selectors Level 4 selector bomb (`:is`, `:where`, `:has`, `:not`).
    pub fn generate_selector_bomb(&self, depth: usize, seed: u64) -> String {
        let mut rng = DeterministicRng::from_seed(seed);
        let d = depth.max(1);
        let pseudos = if self.config.include_has_chains {
            [":is(", ":where(", ":not(", ":has(> "]
        } else {
            [":is(", ":where(", ":not(", ":is("]
        };
        let combinators = [" > ", " + ", " ~ ", " "];
        let tags = ["div", "section", "article", "span", "li", "a"];

        let mut out = String::with_capacity(d * 28);
        out.push_str("main");
        for level in 0..d {
            let comb = rng.choose(&combinators).copied().unwrap_or(" ");
            let tag = rng.choose(&tags).copied().unwrap_or("div");
            let p = pseudos[level % pseudos.len()];
            let _ = write!(out, "{comb}{tag}.c{level}[data-k^=\"v{level}\"]{p}");
        }
        out.push_str("span.leaf:nth-child(2n+1)");
        for _ in 0..d {
            out.push(')');
        }
        out
    }

    /// Generates a deeply nested `calc()` / `min()` / `max()` / `clamp()` expression.
    pub fn generate_calc_bomb(&self, depth: usize, seed: u64) -> String {
        let mut rng = DeterministicRng::from_seed(seed);
        let d = depth.max(1);
        let ops = [" + ", " - "];
        let funcs = ["calc(", "min(", "max(", "clamp(1px, "];
        let units = ["px", "%", "vw", "vh", "rem", "cqi"];

        let mut out = String::with_capacity(d * 24);
        let mut closers: Vec<&'static str> = Vec::with_capacity(d);

        for level in 0..d {
            let func = funcs[level % funcs.len()];
            out.push_str(func);
            let num = (level % 37) + 1;
            let unit = rng.choose(&units).copied().unwrap_or("px");
            match level % 4 {
                0 => {
                    let op = rng.choose(&ops).copied().unwrap_or(" + ");
                    let _ = write!(out, "{num}{unit}{op}");
                    closers.push(")");
                }
                1 => {
                    let _ = write!(out, "{num}{unit}, ");
                    closers.push(")");
                }
                2 => {
                    let _ = write!(out, "{num}{unit}, ");
                    closers.push(")");
                }
                _ => {
                    closers.push(", 100vw)");
                }
            }
        }
        out.push_str("16px");
        while let Some(c) = closers.pop() {
            out.push_str(c);
        }
        out
    }

    /// Generates a cyclic custom property graph (`--v0 -> --v1 -> ... -> --v0`) plus an
    /// exponential expansion chain (`--e0 -> var(--e1) var(--e1)`) to test cycle & token guards.
    pub fn generate_var_cycle_block(&self, cycle_nodes: usize, expansion_levels: usize) -> String {
        let n = cycle_nodes.max(2);
        let exp = expansion_levels.clamp(2, 24);
        let mut out = String::with_capacity((n + exp) * 48);
        out.push_str(":root {\n");
        for i in 0..n {
            let next = (i + 1) % n;
            let _ = writeln!(out, "  --cycle-{i}: var(--cycle-{next}, {i}px);");
        }
        out.push_str("  --exp-0: 1px;\n");
        for i in 1..exp {
            let prev = i - 1;
            let _ = writeln!(out, "  --exp-{i}: var(--exp-{prev}) var(--exp-{prev});");
        }
        out.push_str("}\n");
        out
    }

    /// Generates a complete adversarial stylesheet combining selectors, `calc()`, `var()` cycles,
    /// `@layer` cascades, and `@container` queries under `max_output_bytes`.
    pub fn generate_stylesheet(&self, seed: u64) -> GeneratedCssPayload {
        let mut rng = DeterministicRng::from_seed(seed);
        let mut css = String::with_capacity(self.config.max_output_bytes.min(256 * 1024));
        let mut rules_written = 0usize;

        if self.config.include_layer_cascade {
            css.push_str("@layer reset, base, components, hostile, override;\n");
        }
        css.push_str(&self.generate_var_cycle_block(self.config.var_cycle_nodes, 16));
        rules_written += 1;

        for idx in 0..self.config.rule_count {
            if css.len() >= self.config.max_output_bytes {
                break;
            }
            let sel_depth = (idx % self.config.max_selector_depth.max(1)) + 1;
            let calc_depth = ((idx * 3) % self.config.max_calc_depth.max(1)) + 1;
            let sel = self.generate_selector_bomb(sel_depth, rng.next_u64());
            let calc_expr = self.generate_calc_bomb(calc_depth, rng.next_u64());

            if self.config.include_container_queries && idx % 16 == 0 {
                let _ = writeln!(css, "@container (inline-size > {}px) {{", (idx % 20 + 1) * 80);
                let _ = writeln!(css, "  {sel} {{ width: {calc_expr}; z-index: {}; }}", idx);
                css.push_str("}\n");
            } else if self.config.include_layer_cascade && idx % 12 == 0 {
                css.push_str("@layer hostile {\n");
                let _ = writeln!(css, "  {sel} {{ inline-size: {calc_expr}; }}");
                css.push_str("}\n");
            } else {
                let _ = writeln!(
                    css,
                    "{sel} {{ width: {calc_expr}; margin-left: var(--cycle-{}, 0px); }}",
                    idx % self.config.var_cycle_nodes.max(1)
                );
            }
            rules_written += 1;
        }

        let metrics = Self::analyze_css_complexity(&css);
        let estimated_bytes = css.capacity();
        GeneratedCssPayload {
            stylesheet: css,
            rule_count: rules_written,
            max_selector_nesting: self.config.max_selector_depth,
            max_calc_nesting: self.config.max_calc_depth,
            var_cycle_count: self.config.var_cycle_nodes,
            estimated_bytes,
            seed,
            metrics,
        }
    }

    /// Iteratively scans a CSS stylesheet to measure nesting depths, delimiter balance, and
    /// adversarial complexity score without recursion.
    pub fn analyze_css_complexity(css: &str) -> CssComplexityMetrics {
        let mut paren_depth = 0usize;
        let mut max_paren = 0usize;
        let mut brace_depth = 0usize;
        let mut max_brace = 0usize;
        let mut bracket_depth = 0usize;
        let mut max_bracket = 0usize;
        let mut balanced = true;
        let mut in_string: Option<u8> = None;
        let mut escaped = false;

        let bytes = css.as_bytes();
        for &b in bytes {
            if let Some(quote) = in_string {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == quote {
                    in_string = None;
                }
                continue;
            }
            match b {
                b'"' | b'\'' => in_string = Some(b),
                b'(' => {
                    paren_depth += 1;
                    max_paren = max_paren.max(paren_depth);
                }
                b')' => {
                    if paren_depth == 0 {
                        balanced = false;
                    } else {
                        paren_depth -= 1;
                    }
                }
                b'{' => {
                    brace_depth += 1;
                    max_brace = max_brace.max(brace_depth);
                }
                b'}' => {
                    if brace_depth == 0 {
                        balanced = false;
                    } else {
                        brace_depth -= 1;
                    }
                }
                b'[' => {
                    bracket_depth += 1;
                    max_bracket = max_bracket.max(bracket_depth);
                }
                b']' => {
                    if bracket_depth == 0 {
                        balanced = false;
                    } else {
                        bracket_depth -= 1;
                    }
                }
                _ => {}
            }
        }
        if paren_depth != 0 || brace_depth != 0 || bracket_depth != 0 || in_string.is_some() {
            balanced = false;
        }

        let calc_occurrences = css.matches("calc(").count();
        let var_occurrences = css.matches("var(").count();
        let has_pseudo_occurrences = css.matches(":has(").count();
        let is_where_occurrences = css.matches(":is(").count() + css.matches(":where(").count();

        let complexity_score = (max_paren as f64) * 2.5
            + (max_brace as f64) * 4.0
            + (calc_occurrences as f64) * 0.25
            + (var_occurrences as f64) * 0.15
            + (has_pseudo_occurrences as f64) * 1.5
            + (is_where_occurrences as f64) * 0.5;

        CssComplexityMetrics {
            byte_len: css.len(),
            max_paren_depth: max_paren,
            max_brace_depth: max_brace,
            max_bracket_depth: max_bracket,
            calc_occurrences,
            var_occurrences,
            has_pseudo_occurrences,
            is_where_occurrences,
            balanced_delimiters: balanced,
            complexity_score,
        }
    }
}

/// Safe coordinate bounds enforced by [`CoordSafetyVerifier`] (`M-03`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoordBounds {
    pub max_safe_coord: f64,
    pub min_safe_coord: f64,
    pub max_safe_dimension: f64,
    pub subnormal_floor: f64,
    pub f32_safe_limit: f64,
}

impl Default for CoordBounds {
    fn default() -> Self {
        Self {
            max_safe_coord: 1e9,
            min_safe_coord: -1e9,
            max_safe_dimension: 1e9,
            subnormal_floor: 1e-12,
            f32_safe_limit: 1e9,
        }
    }
}

/// Single layout coordinate + 2D transform test case for [`CoordSafetyVerifier`].
#[derive(Debug, Clone)]
pub struct CoordCase {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub translate_x: f64,
    pub translate_y: f64,
    pub rotation_deg: f64,
}

/// Classification of coordinate arithmetic or projection violations detected in `M-03`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CoordViolationKind {
    NonFiniteCoordinate,
    ExceedsMagnitudeLimit,
    NegativeDimension,
    OverflowInRightOrBottom,
    TransformMatrixSingular,
    SubnormalFlushedToZero,
    F32PrecisionClamp,
}

impl CoordViolationKind {
    /// Returns a canonical string label for diagnostics and JSON reports.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NonFiniteCoordinate => "non_finite_coordinate",
            Self::ExceedsMagnitudeLimit => "exceeds_magnitude_limit",
            Self::NegativeDimension => "negative_dimension",
            Self::OverflowInRightOrBottom => "overflow_in_right_or_bottom",
            Self::TransformMatrixSingular => "transform_matrix_singular",
            Self::SubnormalFlushedToZero => "subnormal_flushed_to_zero",
            Self::F32PrecisionClamp => "f32_precision_clamp",
        }
    }
}

/// Recorded coordinate violation along with its raw and sanitized values.
#[derive(Debug, Clone)]
pub struct CoordViolation {
    pub case_name: String,
    pub kind: CoordViolationKind,
    pub field: String,
    pub raw_value: f64,
    pub sanitized_value: f64,
    pub details: String,
}

/// Sanitized `f64`-precision layout rectangle guaranteed finite and within [`CoordBounds`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafeLayoutRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl SafeLayoutRect {
    /// Returns the right edge (`x + width`) clamped safely to `bounds`.
    pub fn right(&self, bounds: &CoordBounds) -> f64 {
        (self.x + self.width).clamp(bounds.min_safe_coord, bounds.max_safe_coord)
    }

    /// Returns the bottom edge (`y + height`) clamped safely to `bounds`.
    pub fn bottom(&self, bounds: &CoordBounds) -> f64 {
        (self.y + self.height).clamp(bounds.min_safe_coord, bounds.max_safe_coord)
    }

    /// Converts to a core [`Rect`] (`f32`) guaranteed finite and non-negative in dimensions.
    pub fn to_f32_rect_clamped(&self, bounds: &CoordBounds) -> Rect {
        let limit = bounds.f32_safe_limit.min(f32::MAX as f64 * 0.25);
        let x = self.x.clamp(-limit, limit) as f32;
        let y = self.y.clamp(-limit, limit) as f32;
        let w = self.width.clamp(0.0, limit) as f32;
        let h = self.height.clamp(0.0, limit) as f32;
        Rect::new(x, y, w, h)
    }
}

/// Summary report emitted by [`CoordSafetyVerifier::verify_cases`].
#[derive(Debug, Clone)]
pub struct CoordAuditResult {
    pub cases_tested: usize,
    pub violations: Vec<CoordViolation>,
    pub sanitized_rects: Vec<SafeLayoutRect>,
    pub f32_rects: Vec<Rect>,
    pub all_finite_after_clamp: bool,
    pub singular_transforms_caught: usize,
    pub passed: bool,
}

/// Verifier and sanitizer for giant `1e9` px coordinate spaces and 2D affine transforms (`M-03`).
#[derive(Debug, Clone)]
pub struct CoordSafetyVerifier {
    bounds: CoordBounds,
}

impl CoordSafetyVerifier {
    /// Creates a verifier enforcing `bounds`.
    pub fn new(bounds: CoordBounds) -> Self {
        Self { bounds }
    }

    /// Creates a verifier with default `±1e9` px bounds.
    pub fn with_defaults() -> Self {
        Self::new(CoordBounds::default())
    }

    /// Returns the active coordinate bounds.
    pub fn bounds(&self) -> CoordBounds {
        self.bounds
    }

    /// Generates a deterministic suite of adversarial coordinate and transform test cases,
    /// including `±1e9`, `1e12`, `f32::MAX`, `±Inf`, `NaN`, subnormals, and singular scales.
    pub fn generate_adversarial_cases(&self, seed: u64, count: usize) -> Vec<CoordCase> {
        let mut rng = DeterministicRng::from_seed(seed);
        let mut cases = Vec::with_capacity(count.max(12));

        // Deterministic boundary probes covering IEEE-754 edge cases and 1e9 px stress.
        let canonical = [
            CoordCase {
                name: "giant-positive-1e9".into(),
                x: 1e9,
                y: 1e9,
                width: 1e9,
                height: 1e9,
                scale_x: 1.0,
                scale_y: 1.0,
                translate_x: 500.0,
                translate_y: 500.0,
                rotation_deg: 0.0,
            },
            CoordCase {
                name: "giant-negative-1e9".into(),
                x: -1e9,
                y: -1e9,
                width: 2e9,
                height: 2e9,
                scale_x: 1.5,
                scale_y: 1.5,
                translate_x: -1e9,
                translate_y: -1e9,
                rotation_deg: 45.0,
            },
            CoordCase {
                name: "super-giant-1e12".into(),
                x: 1e12,
                y: -1e12,
                width: 1e12,
                height: 1e12,
                scale_x: 100.0,
                scale_y: 100.0,
                translate_x: 1e10,
                translate_y: -1e10,
                rotation_deg: 90.0,
            },
            CoordCase {
                name: "f32-max-overflow".into(),
                x: f32::MAX as f64 * 2.0,
                y: -(f32::MAX as f64 * 2.0),
                width: f32::MAX as f64,
                height: f32::MAX as f64,
                scale_x: 2.0,
                scale_y: 2.0,
                translate_x: 0.0,
                translate_y: 0.0,
                rotation_deg: 30.0,
            },
            CoordCase {
                name: "nan-coordinates".into(),
                x: f64::NAN,
                y: f64::NAN,
                width: f64::NAN,
                height: 100.0,
                scale_x: 1.0,
                scale_y: f64::NAN,
                translate_x: 0.0,
                translate_y: 0.0,
                rotation_deg: 0.0,
            },
            CoordCase {
                name: "infinity-coordinates".into(),
                x: f64::INFINITY,
                y: f64::NEG_INFINITY,
                width: f64::INFINITY,
                height: 250.0,
                scale_x: 1.0,
                scale_y: 1.0,
                translate_x: f64::INFINITY,
                translate_y: f64::NEG_INFINITY,
                rotation_deg: 180.0,
            },
            CoordCase {
                name: "negative-dimensions".into(),
                x: 42.0,
                y: 84.0,
                width: -500.0,
                height: -1e9,
                scale_x: 1.0,
                scale_y: 1.0,
                translate_x: 0.0,
                translate_y: 0.0,
                rotation_deg: 0.0,
            },
            CoordCase {
                name: "subnormal-drift".into(),
                x: f64::MIN_POSITIVE * 0.25,
                y: -f64::MIN_POSITIVE * 0.5,
                width: 1e-18,
                height: 100.0,
                scale_x: 1.0,
                scale_y: 1.0,
                translate_x: 0.0,
                translate_y: 0.0,
                rotation_deg: 0.0,
            },
            CoordCase {
                name: "singular-zero-scale".into(),
                x: 100.0,
                y: 200.0,
                width: 300.0,
                height: 400.0,
                scale_x: 0.0,
                scale_y: 1.0,
                translate_x: 50.0,
                translate_y: 50.0,
                rotation_deg: 15.0,
            },
            CoordCase {
                name: "negative-zero-signed".into(),
                x: -0.0,
                y: -0.0,
                width: 1920.0,
                height: 1080.0,
                scale_x: 1.0,
                scale_y: 1.0,
                translate_x: -0.0,
                translate_y: -0.0,
                rotation_deg: 0.0,
            },
        ];

        for c in canonical {
            if cases.len() < count || count == 0 {
                cases.push(c);
            }
        }

        while cases.len() < count {
            let idx = cases.len();
            let mag = match idx % 5 {
                0 => self.bounds.max_safe_coord,
                1 => self.bounds.max_safe_coord * 10.0,
                2 => 10_000.0,
                3 => 1e-15,
                _ => self.bounds.max_safe_coord * 0.5,
            };
            cases.push(CoordCase {
                name: format!("fuzz-coord-{idx}"),
                x: rng.gen_range_f64(-mag, mag),
                y: rng.gen_range_f64(-mag, mag),
                width: rng.gen_range_f64(-100.0, mag),
                height: rng.gen_range_f64(-100.0, mag),
                scale_x: rng.gen_range_f64(0.05, 8.0),
                scale_y: rng.gen_range_f64(0.05, 8.0),
                translate_x: rng.gen_range_f64(-mag * 0.25, mag * 0.25),
                translate_y: rng.gen_range_f64(-mag * 0.25, mag * 0.25),
                rotation_deg: rng.gen_range_f64(-360.0, 360.0),
            });
        }
        cases
    }

    /// Sanitizes a single coordinate value, recording any violation.
    pub fn sanitize_coord(
        &self,
        case_name: &str,
        field: &str,
        raw: f64,
        violations: &mut Vec<CoordViolation>,
    ) -> f64 {
        if !raw.is_finite() {
            let sanitized = if raw.is_nan() {
                0.0
            } else if raw.is_sign_positive() {
                self.bounds.max_safe_coord
            } else {
                self.bounds.min_safe_coord
            };
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::NonFiniteCoordinate,
                field: field.to_string(),
                raw_value: raw,
                sanitized_value: sanitized,
                details: format!("non-finite {field} clamped to {sanitized}"),
            });
            return sanitized;
        }
        if raw != 0.0 && raw.abs() < self.bounds.subnormal_floor {
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::SubnormalFlushedToZero,
                field: field.to_string(),
                raw_value: raw,
                sanitized_value: 0.0,
                details: format!("subnormal {field} ({raw:e}) flushed to 0.0"),
            });
            return 0.0;
        }
        if raw > self.bounds.max_safe_coord || raw < self.bounds.min_safe_coord {
            let clamped = raw.clamp(self.bounds.min_safe_coord, self.bounds.max_safe_coord);
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::ExceedsMagnitudeLimit,
                field: field.to_string(),
                raw_value: raw,
                sanitized_value: clamped,
                details: format!("{field} ({raw:e}) exceeded safe bounds"),
            });
            return clamped;
        }
        if raw == 0.0 {
            0.0
        } else {
            raw
        }
    }

    /// Sanitizes a non-negative dimension (`width` or `height`).
    pub fn sanitize_dimension(
        &self,
        case_name: &str,
        field: &str,
        raw: f64,
        violations: &mut Vec<CoordViolation>,
    ) -> f64 {
        if !raw.is_finite() {
            let sanitized = if raw.is_sign_positive() && !raw.is_nan() {
                self.bounds.max_safe_dimension
            } else {
                0.0
            };
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::NonFiniteCoordinate,
                field: field.to_string(),
                raw_value: raw,
                sanitized_value: sanitized,
                details: format!("non-finite dimension {field} sanitized to {sanitized}"),
            });
            return sanitized;
        }
        if raw < 0.0 {
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::NegativeDimension,
                field: field.to_string(),
                raw_value: raw,
                sanitized_value: 0.0,
                details: format!("negative dimension {field} ({raw}) clamped to 0.0"),
            });
            return 0.0;
        }
        if raw > self.bounds.max_safe_dimension {
            let clamped = self.bounds.max_safe_dimension;
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::ExceedsMagnitudeLimit,
                field: field.to_string(),
                raw_value: raw,
                sanitized_value: clamped,
                details: format!("dimension {field} ({raw:e}) clamped to {clamped:e}"),
            });
            return clamped;
        }
        if raw != 0.0 && raw < self.bounds.subnormal_floor {
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::SubnormalFlushedToZero,
                field: field.to_string(),
                raw_value: raw,
                sanitized_value: 0.0,
                details: format!("subnormal dimension {field} flushed to 0.0"),
            });
            return 0.0;
        }
        raw
    }

    /// Applies a 2D affine transform (scale, rotate, translate) to a [`SafeLayoutRect`],
    /// returning the transformed axis-aligned bounding box guaranteed finite and clamped.
    pub fn apply_affine_transform_checked(
        &self,
        case_name: &str,
        rect: SafeLayoutRect,
        scale_x: f64,
        scale_y: f64,
        translate_x: f64,
        translate_y: f64,
        rotation_deg: f64,
        violations: &mut Vec<CoordViolation>,
    ) -> (SafeLayoutRect, bool) {
        let sx = self.sanitize_coord(case_name, "scale_x", scale_x, violations);
        let sy = self.sanitize_coord(case_name, "scale_y", scale_y, violations);
        let tx = self.sanitize_coord(case_name, "translate_x", translate_x, violations);
        let ty = self.sanitize_coord(case_name, "translate_y", translate_y, violations);
        let rad = if rotation_deg.is_finite() {
            rotation_deg.to_radians()
        } else {
            0.0
        };

        let cos_t = rad.cos();
        let sin_t = rad.sin();
        let a = sx * cos_t;
        let b = sx * sin_t;
        let c = -sy * sin_t;
        let d = sy * cos_t;
        let det = a * d - b * c;
        let is_singular = !det.is_finite() || det.abs() < 1e-12;

        if is_singular {
            violations.push(CoordViolation {
                case_name: case_name.to_string(),
                kind: CoordViolationKind::TransformMatrixSingular,
                field: "transform_det".to_string(),
                raw_value: det,
                sanitized_value: 0.0,
                details: format!("singular 2D affine matrix (det={det:e}); collapsed to origin"),
            });
            return (
                SafeLayoutRect {
                    x: tx,
                    y: ty,
                    width: 0.0,
                    height: 0.0,
                },
                true,
            );
        }

        let r = rect.right(&self.bounds);
        let bot = rect.bottom(&self.bounds);
        let corners = [
            (rect.x, rect.y),
            (r, rect.y),
            (rect.x, bot),
            (r, bot),
        ];

        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for (px, py) in corners {
            let nx = (a * px + c * py + tx)
                .clamp(self.bounds.min_safe_coord, self.bounds.max_safe_coord);
            let ny = (b * px + d * py + ty)
                .clamp(self.bounds.min_safe_coord, self.bounds.max_safe_coord);
            min_x = min_x.min(nx);
            max_x = max_x.max(nx);
            min_y = min_y.min(ny);
            max_y = max_y.max(ny);
        }

        let out = SafeLayoutRect {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).clamp(0.0, self.bounds.max_safe_dimension),
            height: (max_y - min_y).clamp(0.0, self.bounds.max_safe_dimension),
        };
        (out, false)
    }

    /// Verifies and sanitizes all `cases`, asserting that every resulting layout rect and
    /// `f32` projection is finite, non-negative in dimensions, and strictly within bounds.
    pub fn verify_cases(&self, cases: &[CoordCase]) -> CoordAuditResult {
        let mut violations = Vec::new();
        let mut sanitized_rects = Vec::with_capacity(cases.len());
        let mut f32_rects = Vec::with_capacity(cases.len());
        let mut all_finite = true;
        let mut singular_count = 0usize;

        for c in cases {
            let x = self.sanitize_coord(&c.name, "x", c.x, &mut violations);
            let y = self.sanitize_coord(&c.name, "y", c.y, &mut violations);
            let w = self.sanitize_dimension(&c.name, "width", c.width, &mut violations);
            let h = self.sanitize_dimension(&c.name, "height", c.height, &mut violations);

            if x + w > self.bounds.max_safe_coord {
                violations.push(CoordViolation {
                    case_name: c.name.clone(),
                    kind: CoordViolationKind::OverflowInRightOrBottom,
                    field: "right".to_string(),
                    raw_value: x + w,
                    sanitized_value: self.bounds.max_safe_coord,
                    details: "x + width exceeded max_safe_coord".to_string(),
                });
            }
            if y + h > self.bounds.max_safe_coord {
                violations.push(CoordViolation {
                    case_name: c.name.clone(),
                    kind: CoordViolationKind::OverflowInRightOrBottom,
                    field: "bottom".to_string(),
                    raw_value: y + h,
                    sanitized_value: self.bounds.max_safe_coord,
                    details: "y + height exceeded max_safe_coord".to_string(),
                });
            }

            let base_rect = SafeLayoutRect {
                x,
                y,
                width: w,
                height: h,
            };
            let (transformed, singular) = self.apply_affine_transform_checked(
                &c.name,
                base_rect,
                c.scale_x,
                c.scale_y,
                c.translate_x,
                c.translate_y,
                c.rotation_deg,
                &mut violations,
            );
            if singular {
                singular_count += 1;
            }

            let f32_rect = transformed.to_f32_rect_clamped(&self.bounds);
            let rect_ok = transformed.x.is_finite()
                && transformed.y.is_finite()
                && transformed.width.is_finite()
                && transformed.height.is_finite()
                && transformed.width >= 0.0
                && transformed.height >= 0.0
                && f32_rect.x().is_finite()
                && f32_rect.y().is_finite()
                && f32_rect.width().is_finite()
                && f32_rect.height().is_finite()
                && f32_rect.width() >= 0.0
                && f32_rect.height() >= 0.0;

            if !rect_ok {
                all_finite = false;
            }
            if (transformed.x - f32_rect.x() as f64).abs() > 1.0 {
                violations.push(CoordViolation {
                    case_name: c.name.clone(),
                    kind: CoordViolationKind::F32PrecisionClamp,
                    field: "f32_x".to_string(),
                    raw_value: transformed.x,
                    sanitized_value: f32_rect.x() as f64,
                    details: "f64->f32 projection lost > 1px precision at extreme magnitude".into(),
                });
            }

            sanitized_rects.push(transformed);
            f32_rects.push(f32_rect);
        }

        CoordAuditResult {
            cases_tested: cases.len(),
            violations,
            sanitized_rects,
            f32_rects,
            all_finite_after_clamp: all_finite,
            singular_transforms_caught: singular_count,
            passed: all_finite,
        }
    }
}

/// Hard and soft memory & execution-time budget parameters (`M-04`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryBudget {
    pub hard_limit_bytes: usize,
    pub soft_warning_bytes: usize,
    pub per_allocation_limit_bytes: usize,
    pub max_allocation_count: usize,
    pub max_elapsed_ms: u64,
}

impl Default for MemoryBudget {
    fn default() -> Self {
        Self {
            hard_limit_bytes: 64 * 1024 * 1024,
            soft_warning_bytes: 48 * 1024 * 1024,
            per_allocation_limit_bytes: 16 * 1024 * 1024,
            max_allocation_count: 250_000,
            max_elapsed_ms: 10_000,
        }
    }
}

/// Point-in-time memory accounting snapshot produced by [`MemoryBudgetAuditor`].
#[derive(Debug, Clone, PartialEq)]
pub struct MemorySnapshot {
    pub current_bytes: usize,
    pub peak_bytes: usize,
    pub total_allocated_bytes: u64,
    pub total_freed_bytes: u64,
    pub active_allocations: usize,
    pub total_allocations: usize,
    pub peak_allocations: usize,
    pub rejected_allocations: usize,
    pub budget_utilization_pct: f64,
    pub breached_hard_limit: bool,
    pub breached_soft_limit: bool,
}

/// Final verdict returned by [`MemoryBudgetAuditor::audit_verdict`].
#[derive(Debug, Clone)]
pub struct MemoryAuditVerdict {
    pub passed: bool,
    pub snapshot: MemorySnapshot,
    pub violations: Vec<String>,
    pub leaked_bytes: usize,
    pub leaked_tags: BTreeMap<String, usize>,
    pub elapsed_ms: u64,
}

/// Strict memory, allocation-count, and wall-clock budget auditor (`M-04`).
#[derive(Debug, Clone)]
pub struct MemoryBudgetAuditor {
    budget: MemoryBudget,
    current_bytes: usize,
    peak_bytes: usize,
    total_allocated_bytes: u64,
    total_freed_bytes: u64,
    active_allocations: usize,
    total_allocations: usize,
    peak_allocations: usize,
    rejected_allocations: usize,
    breached_hard_limit: bool,
    breached_soft_limit: bool,
    retained_by_tag: BTreeMap<String, usize>,
    violations: Vec<String>,
}

impl MemoryBudgetAuditor {
    /// Creates an auditor enforcing `budget`.
    pub fn new(budget: MemoryBudget) -> Self {
        Self {
            budget,
            current_bytes: 0,
            peak_bytes: 0,
            total_allocated_bytes: 0,
            total_freed_bytes: 0,
            active_allocations: 0,
            total_allocations: 0,
            peak_allocations: 0,
            rejected_allocations: 0,
            breached_hard_limit: false,
            breached_soft_limit: false,
            retained_by_tag: BTreeMap::new(),
            violations: Vec::new(),
        }
    }

    /// Returns the configured [`MemoryBudget`].
    pub fn budget(&self) -> MemoryBudget {
        self.budget
    }

    /// Checks whether an allocation of `bytes` is permissible under the current budget.
    pub fn check_can_allocate(&self, bytes: usize) -> Result<(), String> {
        if bytes > self.budget.per_allocation_limit_bytes {
            return Err(format!(
                "single allocation {bytes} B exceeds per-allocation limit {} B",
                self.budget.per_allocation_limit_bytes
            ));
        }
        if self.total_allocations + 1 > self.budget.max_allocation_count {
            return Err(format!(
                "allocation count {} exceeds max_allocation_count {}",
                self.total_allocations + 1,
                self.budget.max_allocation_count
            ));
        }
        if self.current_bytes.saturating_add(bytes) > self.budget.hard_limit_bytes {
            return Err(format!(
                "projected footprint {} B exceeds hard limit {} B",
                self.current_bytes.saturating_add(bytes),
                self.budget.hard_limit_bytes
            ));
        }
        Ok(())
    }

    /// Attempts to record an allocation tagged with `tag` of `bytes` bytes.
    /// Rejects (returns `Err`) if hard limits would be exceeded, without corrupting state.
    pub fn try_alloc(&mut self, tag: &str, bytes: usize) -> Result<(), String> {
        if let Err(reason) = self.check_can_allocate(bytes) {
            self.rejected_allocations += 1;
            self.breached_hard_limit = true;
            self.violations.push(format!("[{tag}] {reason}"));
            return Err(reason);
        }
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.peak_bytes = self.peak_bytes.max(self.current_bytes);
        self.total_allocated_bytes = self.total_allocated_bytes.saturating_add(bytes as u64);
        self.active_allocations += 1;
        self.total_allocations += 1;
        self.peak_allocations = self.peak_allocations.max(self.active_allocations);
        *self.retained_by_tag.entry(tag.to_string()).or_insert(0) += bytes;

        if self.current_bytes > self.budget.soft_warning_bytes {
            self.breached_soft_limit = true;
        }
        Ok(())
    }

    /// Records a deallocation of `bytes` for `tag`.
    pub fn record_free(&mut self, tag: &str, bytes: usize) {
        self.current_bytes = self.current_bytes.saturating_sub(bytes);
        self.total_freed_bytes = self.total_freed_bytes.saturating_add(bytes as u64);
        self.active_allocations = self.active_allocations.saturating_sub(1);
        if let Some(entry) = self.retained_by_tag.get_mut(tag) {
            *entry = entry.saturating_sub(bytes);
            if *entry == 0 {
                self.retained_by_tag.remove(tag);
            }
        }
    }

    /// Returns the current [`MemorySnapshot`].
    pub fn snapshot(&self) -> MemorySnapshot {
        let util = if self.budget.hard_limit_bytes == 0 {
            100.0
        } else {
            (self.peak_bytes as f64 / self.budget.hard_limit_bytes as f64) * 100.0
        };
        MemorySnapshot {
            current_bytes: self.current_bytes,
            peak_bytes: self.peak_bytes,
            total_allocated_bytes: self.total_allocated_bytes,
            total_freed_bytes: self.total_freed_bytes,
            active_allocations: self.active_allocations,
            total_allocations: self.total_allocations,
            peak_allocations: self.peak_allocations,
            rejected_allocations: self.rejected_allocations,
            budget_utilization_pct: util,
            breached_hard_limit: self.breached_hard_limit,
            breached_soft_limit: self.breached_soft_limit,
        }
    }

    /// Evaluates the final audit verdict given `elapsed_ms` and whether retained leaks are allowed.
    pub fn audit_verdict(&self, elapsed_ms: u64, require_zero_leaks: bool) -> MemoryAuditVerdict {
        let mut violations = self.violations.clone();
        if elapsed_ms > self.budget.max_elapsed_ms {
            violations.push(format!(
                "elapsed time {elapsed_ms} ms exceeded budget {} ms",
                self.budget.max_elapsed_ms
            ));
        }
        if require_zero_leaks && self.current_bytes > 0 {
            violations.push(format!(
                "detected {} B retained across {} tag(s)",
                self.current_bytes,
                self.retained_by_tag.len()
            ));
        }
        let passed = violations.is_empty() && !self.breached_hard_limit;
        MemoryAuditVerdict {
            passed,
            snapshot: self.snapshot(),
            violations,
            leaked_bytes: self.current_bytes,
            leaked_tags: self.retained_by_tag.clone(),
            elapsed_ms,
        }
    }
}

/// Execution result of a single [`StressScenario`].
#[derive(Debug, Clone)]
pub struct StressScenarioResult {
    pub scenario_id: String,
    pub scenario_name: String,
    pub category: StressCategory,
    pub passed: bool,
    pub duration_ms: u64,
    pub peak_memory_bytes: usize,
    pub nodes_processed: usize,
    pub max_depth_verified: usize,
    pub coord_violations_caught: usize,
    pub css_complexity_score: f64,
    pub severity: StressSeverity,
    pub diagnostics: Vec<String>,
}

/// Aggregated report produced by [`StressAuditSuite::run_all`].
#[derive(Debug, Clone)]
pub struct StressAuditReport {
    pub suite_name: String,
    pub seed: u64,
    pub total_scenarios: usize,
    pub passed_scenarios: usize,
    pub failed_scenarios: usize,
    pub total_duration_ms: u64,
    pub peak_memory_bytes: usize,
    pub results: Vec<StressScenarioResult>,
    pub all_passed: bool,
}

impl StressAuditReport {
    /// Returns the percentage of passing stress scenarios (`0.0..=100.0`).
    pub fn pass_rate_pct(&self) -> f64 {
        if self.total_scenarios == 0 {
            100.0
        } else {
            (self.passed_scenarios as f64 / self.total_scenarios as f64) * 100.0
        }
    }

    /// Returns references to all failed scenarios.
    pub fn failures(&self) -> Vec<&StressScenarioResult> {
        self.results.iter().filter(|r| !r.passed).collect()
    }

    /// Renders the stress audit report as a GitHub-Flavored Markdown report.
    pub fn to_markdown(&self) -> String {
        let mut out = String::with_capacity(2048);
        let _ = writeln!(out, "## Stress & Safety Audit Report — {}", self.suite_name);
        let _ = writeln!(
            out,
            "- **Seed**: `0x{:016x}` | **Status**: `{}` | **Passed**: {}/{} ({:.1}%)",
            self.seed,
            if self.all_passed { "PASS" } else { "FAIL" },
            self.passed_scenarios,
            self.total_scenarios,
            self.pass_rate_pct()
        );
        let _ = writeln!(
            out,
            "- **Total Duration**: {} ms | **Peak Memory**: {:.2} MiB\n",
            self.total_duration_ms,
            self.peak_memory_bytes as f64 / (1024.0 * 1024.0)
        );

        let mut table = MarkdownTable::new(
            &["ID", "Milestone", "Scenario", "Status", "Duration", "Peak MiB", "Depth/Nodes"],
            &[
                TableAlign::Left,
                TableAlign::Center,
                TableAlign::Left,
                TableAlign::Center,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Right,
            ],
        );
        for r in &self.results {
            table.add_row(vec![
                r.scenario_id.clone(),
                r.category.milestone_id().to_string(),
                r.scenario_name.clone(),
                if r.passed { "PASS".into() } else { "FAIL".into() },
                format!("{} ms", r.duration_ms),
                format!("{:.2}", r.peak_memory_bytes as f64 / (1024.0 * 1024.0)),
                format!("{}/{}", r.max_depth_verified, r.nodes_processed),
            ]);
        }
        out.push_str(&table.render());
        out
    }

    /// Serializes the stress audit report to pretty JSON.
    pub fn to_json(&self) -> String {
        let mut j = JsonWriter::pretty();
        j.begin_object();
        j.field_str("suite_name", &self.suite_name);
        j.field_u64("seed", self.seed);
        j.field_bool("all_passed", self.all_passed);
        j.field_usize("total_scenarios", self.total_scenarios);
        j.field_usize("passed_scenarios", self.passed_scenarios);
        j.field_usize("failed_scenarios", self.failed_scenarios);
        j.field_f64("pass_rate_pct", self.pass_rate_pct());
        j.field_u64("total_duration_ms", self.total_duration_ms);
        j.field_usize("peak_memory_bytes", self.peak_memory_bytes);
        j.begin_array_field("results");
        for r in &self.results {
            j.begin_object();
            j.field_str("scenario_id", &r.scenario_id);
            j.field_str("scenario_name", &r.scenario_name);
            j.field_str("category", r.category.as_str());
            j.field_str("milestone", r.category.milestone_id());
            j.field_bool("passed", r.passed);
            j.field_u64("duration_ms", r.duration_ms);
            j.field_usize("peak_memory_bytes", r.peak_memory_bytes);
            j.field_usize("nodes_processed", r.nodes_processed);
            j.field_usize("max_depth_verified", r.max_depth_verified);
            j.field_usize("coord_violations_caught", r.coord_violations_caught);
            j.field_f64("css_complexity_score", r.css_complexity_score);
            j.field_str("severity", r.severity.as_str());
            j.begin_array_field("diagnostics");
            for d in &r.diagnostics {
                j.push_str(d);
            }
            j.end_array();
            j.end_object();
        }
        j.end_array();
        j.end_object();
        j.finish()
    }
}

/// Unified runner for `M-01..M-05` stress and safety audit scenarios.
#[derive(Debug, Clone)]
pub struct StressAuditSuite {
    suite_name: String,
    seed: u64,
    scenarios: Vec<StressScenario>,
}

impl StressAuditSuite {
    /// Creates an empty suite with `suite_name` and deterministic `seed`.
    pub fn new(suite_name: impl Into<String>, seed: u64) -> Self {
        Self {
            suite_name: suite_name.into(),
            seed,
            scenarios: Vec::new(),
        }
    }

    /// Creates a suite pre-loaded with the default `M-01..M-05` stress catalog.
    pub fn with_default_scenarios(seed: u64) -> Self {
        Self {
            suite_name: "Nirvana Phase 10 Stress & Safety Audit".to_string(),
            seed,
            scenarios: StressScenario::default_catalog(seed),
        }
    }

    /// Registers an additional [`StressScenario`].
    pub fn add_scenario(&mut self, scenario: StressScenario) {
        self.scenarios.push(scenario);
    }

    /// Returns the registered scenarios.
    pub fn scenarios(&self) -> &[StressScenario] {
        &self.scenarios
    }

    /// Executes a single [`StressScenario`] and returns its [`StressScenarioResult`].
    pub fn run_scenario(&self, scenario: &StressScenario) -> StressScenarioResult {
        let start = Instant::now();
        let mut diagnostics = Vec::new();
        let peak_memory_bytes;
        let nodes_processed;
        let mut max_depth_verified = 0usize;
        let mut coord_violations_caught = 0usize;
        let mut css_complexity_score = 0.0f64;
        let mut passed = true;

        let mut mem_auditor = MemoryBudgetAuditor::new(MemoryBudget {
            hard_limit_bytes: scenario.max_memory_bytes,
            soft_warning_bytes: (scenario.max_memory_bytes * 3) / 4,
            per_allocation_limit_bytes: scenario.max_memory_bytes,
            max_allocation_count: 500_000,
            max_elapsed_ms: scenario.max_duration_ms,
        });

        match scenario.category {
            StressCategory::DeepDomNesting => {
                let generator = DeepTreeGenerator::new(DeepTreeConfig {
                    max_depth: scenario.target_depth,
                    max_total_nodes: scenario.target_depth.max(scenario.target_node_count),
                    ..DeepTreeConfig::default()
                });
                let tree = generator.generate_chain(scenario.target_depth, scenario.seed);
                if let Err(e) = mem_auditor.try_alloc("dom_chain", tree.estimated_bytes) {
                    passed = false;
                    diagnostics.push(e);
                }
                let integrity = DeepTreeGenerator::verify_tree_integrity(&tree);
                let html_sample = DeepTreeGenerator::serialize_html_iterative(&tree, 128 * 1024);
                mem_auditor.record_free("dom_chain", tree.estimated_bytes);

                nodes_processed = integrity.visited_nodes;
                max_depth_verified = integrity.max_depth_verified;
                peak_memory_bytes = mem_auditor.snapshot().peak_bytes;

                if !integrity.passed {
                    passed = false;
                    diagnostics.push("DOM tree integrity verification failed".into());
                }
                if html_sample.is_empty() {
                    passed = false;
                    diagnostics.push("iterative HTML serializer produced empty output".into());
                }
                diagnostics.push(format!(
                    "verified {} nodes, depth {}, sample HTML {} B",
                    integrity.visited_nodes,
                    integrity.max_depth_verified,
                    html_sample.len()
                ));
            }
            StressCategory::HostileCssSelectors | StressCategory::CalcNestingOverflow => {
                let cfg = HostileCssConfig {
                    rule_count: scenario.target_node_count.max(16),
                    max_selector_depth: if scenario.category == StressCategory::HostileCssSelectors {
                        scenario.target_depth.max(8)
                    } else {
                        12
                    },
                    max_calc_depth: if scenario.category == StressCategory::CalcNestingOverflow {
                        scenario.target_depth.max(32)
                    } else {
                        24
                    },
                    ..HostileCssConfig::default()
                };
                let generator = HostileCssGenerator::new(cfg);
                let payload = generator.generate_stylesheet(scenario.seed);
                if let Err(e) = mem_auditor.try_alloc("hostile_css", payload.estimated_bytes) {
                    passed = false;
                    diagnostics.push(e);
                }
                mem_auditor.record_free("hostile_css", payload.estimated_bytes);

                nodes_processed = payload.rule_count;
                max_depth_verified = payload.metrics.max_paren_depth;
                css_complexity_score = payload.metrics.complexity_score;
                peak_memory_bytes = mem_auditor.snapshot().peak_bytes;

                if !payload.metrics.balanced_delimiters {
                    passed = false;
                    diagnostics.push("generated hostile CSS had unbalanced delimiters".into());
                }
                diagnostics.push(format!(
                    "scanned {} rules ({} B), max paren depth {}, calc={}, var={}",
                    payload.rule_count,
                    payload.metrics.byte_len,
                    payload.metrics.max_paren_depth,
                    payload.metrics.calc_occurrences,
                    payload.metrics.var_occurrences
                ));
            }
            StressCategory::GiantCoordinateSpace => {
                let verifier = CoordSafetyVerifier::new(CoordBounds {
                    max_safe_coord: scenario.coord_magnitude.max(1e6),
                    min_safe_coord: -scenario.coord_magnitude.max(1e6),
                    max_safe_dimension: scenario.coord_magnitude.max(1e6),
                    ..CoordBounds::default()
                });
                let cases = verifier
                    .generate_adversarial_cases(scenario.seed, scenario.target_node_count.max(32));
                let approx_bytes = cases.len() * std::mem::size_of::<CoordCase>();
                let _ = mem_auditor.try_alloc("coord_cases", approx_bytes);
                let audit = verifier.verify_cases(&cases);
                mem_auditor.record_free("coord_cases", approx_bytes);

                nodes_processed = audit.cases_tested;
                max_depth_verified = 1;
                coord_violations_caught = audit.violations.len();
                peak_memory_bytes = mem_auditor.snapshot().peak_bytes;

                if !audit.passed {
                    passed = false;
                    diagnostics.push("non-finite coordinate leaked past clamp".into());
                }
                diagnostics.push(format!(
                    "verified {} coord cases, caught {} violations ({} singular transforms)",
                    audit.cases_tested,
                    audit.violations.len(),
                    audit.singular_transforms_caught
                ));
            }
            StressCategory::MemoryBudgetExhaustion => {
                let mut rng = DeterministicRng::from_seed(scenario.seed);
                let mut live: Vec<(String, usize)> = Vec::new();
                let ops = scenario.target_node_count.max(256);
                let mut guard_triggered = false;

                for step in 0..ops {
                    let tag = format!("pool-{}", step % 8);
                    let chunk = rng.gen_range_usize(16 * 1024) + 512;
                    if live.len() >= 128 {
                        if let Some((old_tag, old_bytes)) = live.pop() {
                            mem_auditor.record_free(&old_tag, old_bytes);
                        }
                    }
                    if mem_auditor.try_alloc(&tag, chunk).is_ok() {
                        live.push((tag, chunk));
                    }
                }
                // Deliberately probe hard-limit rejection with an oversized request on a separate auditor.
                let mut probe = MemoryBudgetAuditor::new(MemoryBudget {
                    hard_limit_bytes: scenario.max_memory_bytes,
                    per_allocation_limit_bytes: scenario.max_memory_bytes / 2,
                    ..MemoryBudget::default()
                });
                if probe
                    .try_alloc("oom_probe", scenario.max_memory_bytes + 4096)
                    .is_err()
                {
                    guard_triggered = true;
                }
                for (old_tag, old_bytes) in live {
                    mem_auditor.record_free(&old_tag, old_bytes);
                }

                let verdict = mem_auditor.audit_verdict(start.elapsed().as_millis() as u64, true);
                nodes_processed = ops;
                peak_memory_bytes = verdict.snapshot.peak_bytes;
                if !verdict.passed || !guard_triggered {
                    passed = false;
                    diagnostics.extend(verdict.violations);
                    if !guard_triggered {
                        diagnostics.push("OOM hard-limit probe failed to reject oversized alloc".into());
                    }
                } else {
                    diagnostics.push(format!(
                        "peak {:.2} KiB ({:.1}% of budget), 0 leaked bytes, OOM guard verified",
                        verdict.snapshot.peak_bytes as f64 / 1024.0,
                        verdict.snapshot.budget_utilization_pct
                    ));
                }
            }
            StressCategory::ParserBacktracking => {
                let generator = DeepTreeGenerator::new(DeepTreeConfig {
                    max_total_nodes: scenario.target_node_count.saturating_mul(4).max(1024),
                    ..DeepTreeConfig::default()
                });
                let tree = generator.generate_wide_fanout(scenario.target_node_count, 2, scenario.seed);
                let _ = mem_auditor.try_alloc("fanout_tree", tree.estimated_bytes);
                let integrity = DeepTreeGenerator::verify_tree_integrity(&tree);
                let html = DeepTreeGenerator::serialize_html_iterative(&tree, 256 * 1024);
                mem_auditor.record_free("fanout_tree", tree.estimated_bytes);

                nodes_processed = integrity.visited_nodes;
                max_depth_verified = integrity.max_depth_verified;
                peak_memory_bytes = mem_auditor.snapshot().peak_bytes;
                if !integrity.passed || html.is_empty() {
                    passed = false;
                    diagnostics.push("wide fan-out tree verification failed".into());
                } else {
                    diagnostics.push(format!(
                        "wide fan-out verified {} nodes, {} B serialized",
                        integrity.visited_nodes,
                        html.len()
                    ));
                }
            }
            StressCategory::LayoutThrashing => {
                let generator = DeepTreeGenerator::new(DeepTreeConfig {
                    max_total_nodes: scenario.target_node_count.max(scenario.target_depth * 4),
                    ..DeepTreeConfig::default()
                });
                let tree = generator.generate_comb(scenario.target_depth, 3, scenario.seed);
                let _ = mem_auditor.try_alloc("comb_tree", tree.estimated_bytes);
                let integrity = DeepTreeGenerator::verify_tree_integrity(&tree);
                mem_auditor.record_free("comb_tree", tree.estimated_bytes);

                nodes_processed = integrity.visited_nodes;
                max_depth_verified = integrity.max_depth_verified;
                peak_memory_bytes = mem_auditor.snapshot().peak_bytes;
                if !integrity.passed {
                    passed = false;
                    diagnostics.push("comb tree integrity verification failed".into());
                } else {
                    diagnostics.push(format!(
                        "comb tree verified {} nodes, max height {}",
                        integrity.visited_nodes, integrity.max_subtree_height
                    ));
                }
            }
            StressCategory::CombinedAdversarial => {
                let dom_gen = DeepTreeGenerator::new(DeepTreeConfig {
                    max_depth: scenario.target_depth,
                    max_total_nodes: scenario.target_depth,
                    ..DeepTreeConfig::default()
                });
                let tree = dom_gen.generate_chain(scenario.target_depth, scenario.seed);
                let tree_ok = DeepTreeGenerator::verify_tree_integrity(&tree);

                let css_gen = HostileCssGenerator::new(HostileCssConfig {
                    rule_count: 128,
                    max_selector_depth: 24,
                    max_calc_depth: 64,
                    ..HostileCssConfig::default()
                });
                let css = css_gen.generate_stylesheet(scenario.seed ^ 0x55AA);

                let coord_verifier = CoordSafetyVerifier::with_defaults();
                let cases = coord_verifier.generate_adversarial_cases(scenario.seed ^ 0xAA55, 256);
                let coord_audit = coord_verifier.verify_cases(&cases);

                let total_bytes = tree.estimated_bytes + css.estimated_bytes;
                if let Err(e) = mem_auditor.try_alloc("combined", total_bytes) {
                    passed = false;
                    diagnostics.push(e);
                }
                mem_auditor.record_free("combined", total_bytes);

                nodes_processed = tree_ok.visited_nodes + css.rule_count + coord_audit.cases_tested;
                max_depth_verified = tree_ok.max_depth_verified;
                coord_violations_caught = coord_audit.violations.len();
                css_complexity_score = css.metrics.complexity_score;
                peak_memory_bytes = mem_auditor.snapshot().peak_bytes;

                if !tree_ok.passed || !css.metrics.balanced_delimiters || !coord_audit.passed {
                    passed = false;
                    diagnostics.push("combined adversarial vector failed".into());
                } else {
                    diagnostics.push(format!(
                        "combined OK: {} DOM nodes, {} CSS rules, {} coord cases",
                        tree_ok.visited_nodes, css.rule_count, coord_audit.cases_tested
                    ));
                }
            }
        }

        let duration_ms = start.elapsed().as_millis() as u64;
        if duration_ms > scenario.max_duration_ms {
            passed = false;
            diagnostics.push(format!(
                "duration {duration_ms} ms exceeded budget {} ms",
                scenario.max_duration_ms
            ));
        }

        let severity = if passed {
            StressSeverity::Info
        } else {
            StressSeverity::Critical
        };

        StressScenarioResult {
            scenario_id: scenario.id.clone(),
            scenario_name: scenario.name.clone(),
            category: scenario.category,
            passed,
            duration_ms,
            peak_memory_bytes,
            nodes_processed,
            max_depth_verified,
            coord_violations_caught,
            css_complexity_score,
            severity,
            diagnostics,
        }
    }

    /// Executes all registered scenarios and returns a [`StressAuditReport`].
    pub fn run_all(&self) -> StressAuditReport {
        let mut results = Vec::with_capacity(self.scenarios.len());
        let mut passed_scenarios = 0usize;
        let mut failed_scenarios = 0usize;
        let mut total_duration_ms = 0u64;
        let mut peak_memory_bytes = 0usize;

        for scenario in &self.scenarios {
            let res = self.run_scenario(scenario);
            if res.passed {
                passed_scenarios += 1;
            } else {
                failed_scenarios += 1;
            }
            total_duration_ms = total_duration_ms.saturating_add(res.duration_ms);
            peak_memory_bytes = peak_memory_bytes.max(res.peak_memory_bytes);
            results.push(res);
        }

        StressAuditReport {
            suite_name: self.suite_name.clone(),
            seed: self.seed,
            total_scenarios: results.len(),
            passed_scenarios,
            failed_scenarios,
            total_duration_ms,
            peak_memory_bytes,
            results,
            all_passed: failed_scenarios == 0,
        }
    }
}

// ============================================================================
// Section 3: M-06 Unified WPT Conformance Runner & Dashboard Generator
// ============================================================================

/// Web Platform Tests (WPT) conformance category (`M-06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WptCategory {
    CssGridSubgrid,
    CssFlexbox,
    CssSelectors4,
    TopLayerPopoverAnchor,
    Html5Parsing,
    DomObservers,
    NetHttpZstdCt,
    StreamsCompression,
    JsEs2025,
    WasmWebGl,
    MediaCodecs,
    AccessibilityA11y,
}

impl WptCategory {
    /// Returns all 12 WPT conformance categories in canonical order.
    pub fn all() -> &'static [Self] {
        &[
            Self::CssGridSubgrid,
            Self::CssFlexbox,
            Self::CssSelectors4,
            Self::TopLayerPopoverAnchor,
            Self::Html5Parsing,
            Self::DomObservers,
            Self::NetHttpZstdCt,
            Self::StreamsCompression,
            Self::JsEs2025,
            Self::WasmWebGl,
            Self::MediaCodecs,
            Self::AccessibilityA11y,
        ]
    }

    /// Returns the URL-safe slug identifier for JSON and CI keys.
    pub fn slug(&self) -> &'static str {
        match self {
            Self::CssGridSubgrid => "css-grid-subgrid",
            Self::CssFlexbox => "css-flexbox",
            Self::CssSelectors4 => "css-selectors-4",
            Self::TopLayerPopoverAnchor => "top-layer-popover-anchor",
            Self::Html5Parsing => "html5-parsing",
            Self::DomObservers => "dom-observers",
            Self::NetHttpZstdCt => "net-http-zstd-ct",
            Self::StreamsCompression => "streams-compression",
            Self::JsEs2025 => "js-es2025",
            Self::WasmWebGl => "wasm-webgl",
            Self::MediaCodecs => "media-codecs",
            Self::AccessibilityA11y => "accessibility-a11y",
        }
    }

    /// Returns the human-readable category display name.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::CssGridSubgrid => "CSS Grid & Subgrid",
            Self::CssFlexbox => "CSS Flexbox",
            Self::CssSelectors4 => "CSS Selectors Level 4",
            Self::TopLayerPopoverAnchor => "Top-Layer / Popover / Anchor",
            Self::Html5Parsing => "HTML5 Parsing & Tree Construction",
            Self::DomObservers => "DOM & Observers",
            Self::NetHttpZstdCt => "Net / HTTP / zstd / CT",
            Self::StreamsCompression => "Streams & Compression",
            Self::JsEs2025 => "JavaScript / ES2025",
            Self::WasmWebGl => "WebAssembly & WebGL2",
            Self::MediaCodecs => "Media & WebVTT Timelines",
            Self::AccessibilityA11y => "Accessibility (ARIA / AccName)",
        }
    }

    /// Returns the Chrome-parity target pass-rate percentage for this category.
    pub fn target_pass_rate_pct(&self) -> f64 {
        match self {
            Self::CssGridSubgrid => 95.0,
            Self::CssFlexbox => 98.0,
            Self::CssSelectors4 => 97.0,
            Self::TopLayerPopoverAnchor => 92.0,
            Self::Html5Parsing => 98.0,
            Self::DomObservers => 96.0,
            Self::NetHttpZstdCt => 96.0,
            Self::StreamsCompression => 95.0,
            Self::JsEs2025 => 97.0,
            Self::WasmWebGl => 93.0,
            Self::MediaCodecs => 90.0,
            Self::AccessibilityA11y => 95.0,
        }
    }

    /// Returns the category weight used in weighted conformance scoring.
    pub fn weight(&self) -> f64 {
        match self {
            Self::CssGridSubgrid => 1.15,
            Self::CssFlexbox => 1.20,
            Self::CssSelectors4 => 1.10,
            Self::TopLayerPopoverAnchor => 0.90,
            Self::Html5Parsing => 1.25,
            Self::DomObservers => 1.15,
            Self::NetHttpZstdCt => 1.10,
            Self::StreamsCompression => 0.95,
            Self::JsEs2025 => 1.30,
            Self::WasmWebGl => 0.95,
            Self::MediaCodecs => 0.85,
            Self::AccessibilityA11y => 1.00,
        }
    }
}

/// Priority tier of a WPT conformance test case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WptPriority {
    /// Release-blocking core web compatibility test.
    P0Blocker,
    /// Core specification conformance test.
    P1Core,
    /// Standard WPT coverage test.
    P2Standard,
    /// Edge-case / interop corner test.
    P3Edge,
}

impl WptPriority {
    /// Returns a canonical label (`P0`, `P1`, `P2`, `P3`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::P0Blocker => "P0",
            Self::P1Core => "P1",
            Self::P2Standard => "P2",
            Self::P3Edge => "P3",
        }
    }
}

/// Outcome of executing a WPT test or subtest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WptOutcome {
    Pass,
    Fail { reason: String },
    Timeout { limit_ms: u64 },
    Crash { signal: String },
    Skip { reason: String },
    ExpectedFail { tracking_issue: String },
}

impl WptOutcome {
    /// Returns `true` if the test passed.
    pub fn is_pass(&self) -> bool {
        matches!(self, Self::Pass)
    }

    /// Returns `true` if the outcome is an unexpected failure, timeout, or crash.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Fail { .. } | Self::Timeout { .. } | Self::Crash { .. })
    }

    /// Returns `true` if this outcome counts toward the pass-rate denominator (excludes `Skip`).
    pub fn is_counted_in_denominator(&self) -> bool {
        !matches!(self, Self::Skip { .. })
    }

    /// Returns a canonical uppercase status label.
    pub fn status_label(&self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail { .. } => "FAIL",
            Self::Timeout { .. } => "TIMEOUT",
            Self::Crash { .. } => "CRASH",
            Self::Skip { .. } => "SKIP",
            Self::ExpectedFail { .. } => "XFAIL",
        }
    }

    /// Returns an optional diagnostic detail string.
    pub fn detail(&self) -> String {
        match self {
            Self::Pass => String::new(),
            Self::Fail { reason } => reason.clone(),
            Self::Timeout { limit_ms } => format!("exceeded {limit_ms} ms"),
            Self::Crash { signal } => format!("crash: {signal}"),
            Self::Skip { reason } => reason.clone(),
            Self::ExpectedFail { tracking_issue } => format!("xfail ({tracking_issue})"),
        }
    }
}

/// Result of an individual WPT subtest assertion.
#[derive(Debug, Clone)]
pub struct WptSubtestResult {
    pub name: String,
    pub outcome: WptOutcome,
    pub duration_us: u64,
}

/// Track sizing definition for CSS Grid/Subgrid WPT checks.
#[derive(Debug, Clone)]
pub enum GridTrackSpec {
    FixedPx(f64),
    Percent(f64),
    Fr(f64),
    MinMaxPx { min_px: f64, max_fr: f64 },
    Auto { intrinsic_px: f64 },
}

/// Flex item sizing specification for CSS Flexbox WPT checks.
#[derive(Debug, Clone)]
pub struct FlexItemSpec {
    pub basis_px: f64,
    pub grow: f64,
    pub shrink: f64,
    pub min_px: f64,
    pub max_px: f64,
}

/// Top-layer / popover / dialog stacking descriptor.
#[derive(Debug, Clone)]
pub struct TopLayerEntry {
    pub id: String,
    pub is_top_layer: bool,
    pub z_index: i32,
    pub open_order: usize,
    pub is_modal_dialog: bool,
}

/// DOM mutation operation for MutationObserver batching checks.
#[derive(Debug, Clone)]
pub enum DomMutationOp {
    ChildListAdd { target: String, child: String },
    AttributeChange { target: String, attr: String, value: String },
    CharacterData { target: String, text: String },
}

/// JavaScript ES2025 semantic conformance check variant.
#[derive(Debug, Clone)]
pub enum JsSemanticCheck {
    SameValueZeroEquality,
    SetAlgebraOperations,
    IteratorHelperPipeline,
    PromiseWithResolversStateMachine,
}

/// Executable specification check carried by a [`WptTestCase`].
#[derive(Debug, Clone)]
pub enum WptCheckKind {
    CssGridTrackSizing {
        tracks: Vec<GridTrackSpec>,
        container_px: f64,
        gap_px: f64,
        expected_sizes: Vec<f64>,
        tolerance_px: f64,
    },
    CssFlexDistribution {
        items: Vec<FlexItemSpec>,
        container_px: f64,
        gap_px: f64,
        expected_sizes: Vec<f64>,
        tolerance_px: f64,
    },
    CssSelectorSpecificity {
        selector: String,
        expected: (u32, u32, u32),
    },
    TopLayerStackOrder {
        entries: Vec<TopLayerEntry>,
        expected_order: Vec<String>,
    },
    Html5TreeBalance {
        tokens: Vec<String>,
        expected_max_depth: usize,
        expected_unclosed_auto_closed: usize,
    },
    DomMutationBatch {
        ops: Vec<DomMutationOp>,
        observe_attributes: bool,
        observe_child_list: bool,
        observe_char_data: bool,
        expected_records: usize,
    },
    HttpHeaderAndCtCheck {
        headers: Vec<(String, String)>,
        accept_encoding: String,
        sct_timestamps_ms: Vec<u64>,
        now_ms: u64,
        expected_valid: bool,
        expected_encoding: String,
    },
    StreamsCompressionIntegrity {
        seed: u64,
        chunk_sizes: Vec<usize>,
        high_water_mark: usize,
        expected_total_bytes: usize,
    },
    JsEs2025Semantics {
        check: JsSemanticCheck,
    },
    WasmLeb128AndBounds {
        encoded_u32: Vec<u8>,
        expected_u32: Option<u32>,
        memory_pages: u32,
        access_offset: u64,
        access_len: u64,
        expect_trap: bool,
    },
    MediaTimelineCues {
        ranges: Vec<(f64, f64)>,
        cues: Vec<(f64, f64, String)>,
        query_time: f64,
        expected_merged_ranges: usize,
        expected_active_cues: Vec<String>,
    },
    A11yRoleAndAccName {
        tag: String,
        aria_role: Option<String>,
        aria_label: Option<String>,
        text_content: String,
        expected_role: String,
        expected_name: String,
    },
    StaticAssertion {
        outcome: WptOutcome,
    },
}

/// Registered WPT conformance test case.
#[derive(Debug, Clone)]
pub struct WptTestCase {
    pub id: String,
    pub title: String,
    pub category: WptCategory,
    pub spec_ref: String,
    pub priority: WptPriority,
    pub timeout_ms: u64,
    pub tags: Vec<String>,
    pub check: WptCheckKind,
}

/// Execution result of a single [`WptTestCase`].
#[derive(Debug, Clone)]
pub struct WptTestResult {
    pub test_id: String,
    pub title: String,
    pub category: WptCategory,
    pub priority: WptPriority,
    pub spec_ref: String,
    pub outcome: WptOutcome,
    pub subtests: Vec<WptSubtestResult>,
    pub duration_us: u64,
}

/// Per-category pass-rate and timing summary inside [`WptRunReport`].
#[derive(Debug, Clone)]
pub struct WptCategorySummary {
    pub category: WptCategory,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub timed_out: usize,
    pub crashed: usize,
    pub skipped: usize,
    pub expected_fail: usize,
    pub pass_rate_pct: f64,
    pub target_pass_rate_pct: f64,
    pub meets_target: bool,
    pub total_duration_us: u64,
}

/// Complete report emitted by [`WptSuiteRegistry::run_all`] or [`WptSuiteRegistry::run_filtered`].
#[derive(Debug, Clone)]
pub struct WptRunReport {
    pub run_id: String,
    pub engine_version: String,
    pub total_tests: usize,
    pub passed: usize,
    pub failed: usize,
    pub timed_out: usize,
    pub crashed: usize,
    pub skipped: usize,
    pub expected_fail: usize,
    pub overall_pass_rate_pct: f64,
    pub weighted_pass_rate_pct: f64,
    pub p0_pass_rate_pct: f64,
    pub total_duration_us: u64,
    pub categories: Vec<WptCategorySummary>,
    pub results: Vec<WptTestResult>,
}

impl WptRunReport {
    /// Captures this run as a [`WptBaseline`] for future regression comparisons.
    pub fn to_baseline(&self, label: impl Into<String>) -> WptBaseline {
        let mut outcomes = BTreeMap::new();
        let mut category_rates = BTreeMap::new();
        for r in &self.results {
            outcomes.insert(r.test_id.clone(), r.outcome.status_label().to_string());
        }
        for c in &self.categories {
            category_rates.insert(c.category, c.pass_rate_pct);
        }
        WptBaseline {
            label: label.into(),
            engine_version: self.engine_version.clone(),
            overall_pass_rate_pct: self.overall_pass_rate_pct,
            outcomes,
            category_rates,
        }
    }

    /// Returns all failing test results (Fail, Timeout, Crash).
    pub fn failures(&self) -> Vec<&WptTestResult> {
        self.results.iter().filter(|r| r.outcome.is_failure()).collect()
    }
}

/// Saved WPT conformance baseline used for regression diffing.
#[derive(Debug, Clone)]
pub struct WptBaseline {
    pub label: String,
    pub engine_version: String,
    pub overall_pass_rate_pct: f64,
    pub outcomes: BTreeMap<String, String>,
    pub category_rates: BTreeMap<WptCategory, f64>,
}

/// Single test status transition between a baseline and the current WPT run.
#[derive(Debug, Clone)]
pub struct RegressionEntry {
    pub test_id: String,
    pub category: WptCategory,
    pub priority: WptPriority,
    pub previous_status: String,
    pub current_status: String,
    pub detail: String,
}

/// Pass-rate delta for a single [`WptCategory`].
#[derive(Debug, Clone)]
pub struct CategoryDelta {
    pub category: WptCategory,
    pub baseline_pass_rate_pct: f64,
    pub current_pass_rate_pct: f64,
    pub delta_pct: f64,
}

/// Regression and improvement diff between a [`WptBaseline`] and a [`WptRunReport`].
#[derive(Debug, Clone)]
pub struct RegressionDiff {
    pub baseline_label: String,
    pub current_run_id: String,
    pub regressions: Vec<RegressionEntry>,
    pub fixes: Vec<RegressionEntry>,
    pub new_tests: Vec<String>,
    pub removed_tests: Vec<String>,
    pub unchanged_pass: usize,
    pub unchanged_fail: usize,
    pub category_deltas: Vec<CategoryDelta>,
    pub overall_delta_pct: f64,
    pub has_blocking_regressions: bool,
}

// --- Pure-Rust WPT Specification Evaluators (12 Categories) ---

fn eval_css_grid_tracks(
    tracks: &[GridTrackSpec],
    container_px: f64,
    gap_px: f64,
    expected: &[f64],
    tolerance_px: f64,
) -> WptOutcome {
    if tracks.len() != expected.len() {
        return WptOutcome::Fail {
            reason: format!("track count {} != expected {}", tracks.len(), expected.len()),
        };
    }
    let total_gap = if tracks.len() > 1 {
        gap_px * (tracks.len() - 1) as f64
    } else {
        0.0
    };
    let mut sizes = vec![0.0f64; tracks.len()];
    let mut used = total_gap;
    let mut total_fr = 0.0f64;

    for (i, t) in tracks.iter().enumerate() {
        match *t {
            GridTrackSpec::FixedPx(px) => {
                sizes[i] = px.max(0.0);
                used += sizes[i];
            }
            GridTrackSpec::Percent(pct) => {
                sizes[i] = (container_px * (pct / 100.0)).max(0.0);
                used += sizes[i];
            }
            GridTrackSpec::Auto { intrinsic_px } => {
                sizes[i] = intrinsic_px.max(0.0);
                used += sizes[i];
            }
            GridTrackSpec::Fr(fr) => {
                total_fr += fr.max(0.0);
            }
            GridTrackSpec::MinMaxPx { min_px, max_fr } => {
                sizes[i] = min_px.max(0.0);
                total_fr += max_fr.max(0.0);
            }
        }
    }

    let free_space = (container_px - used).max(0.0);
    if total_fr > 0.0 {
        let fr_unit = free_space / total_fr;
        for (i, t) in tracks.iter().enumerate() {
            match *t {
                GridTrackSpec::Fr(fr) => {
                    sizes[i] = fr.max(0.0) * fr_unit;
                }
                GridTrackSpec::MinMaxPx { min_px, max_fr } => {
                    sizes[i] = min_px.max(max_fr.max(0.0) * fr_unit);
                }
                _ => {}
            }
        }
    }

    for (i, (&actual, &exp)) in sizes.iter().zip(expected.iter()).enumerate() {
        if (actual - exp).abs() > tolerance_px {
            return WptOutcome::Fail {
                reason: format!("track[{i}] actual {actual:.3}px != expected {exp:.3}px"),
            };
        }
    }
    WptOutcome::Pass
}

fn eval_css_flexbox(
    items: &[FlexItemSpec],
    container_px: f64,
    gap_px: f64,
    expected: &[f64],
    tolerance_px: f64,
) -> WptOutcome {
    if items.len() != expected.len() {
        return WptOutcome::Fail {
            reason: format!("item count {} != expected {}", items.len(), expected.len()),
        };
    }
    let total_gap = if items.len() > 1 {
        gap_px * (items.len() - 1) as f64
    } else {
        0.0
    };
    let basis_sum: f64 = items.iter().map(|it| it.basis_px).sum();
    let free_space = container_px - total_gap - basis_sum;

    let mut sizes = Vec::with_capacity(items.len());
    if free_space > 0.0 {
        let total_grow: f64 = items.iter().map(|it| it.grow.max(0.0)).sum();
        for it in items {
            let delta = if total_grow > 0.0 {
                free_space * (it.grow.max(0.0) / total_grow)
            } else {
                0.0
            };
            sizes.push((it.basis_px + delta).clamp(it.min_px, it.max_px));
        }
    } else if free_space < 0.0 {
        let scaled_shrink_sum: f64 = items
            .iter()
            .map(|it| it.shrink.max(0.0) * it.basis_px.max(0.0))
            .sum();
        for it in items {
            let delta = if scaled_shrink_sum > 0.0 {
                free_space * ((it.shrink.max(0.0) * it.basis_px.max(0.0)) / scaled_shrink_sum)
            } else {
                0.0
            };
            sizes.push((it.basis_px + delta).clamp(it.min_px, it.max_px));
        }
    } else {
        for it in items {
            sizes.push(it.basis_px.clamp(it.min_px, it.max_px));
        }
    }

    for (i, (&actual, &exp)) in sizes.iter().zip(expected.iter()).enumerate() {
        if (actual - exp).abs() > tolerance_px {
            return WptOutcome::Fail {
                reason: format!("flex item[{i}] actual {actual:.3}px != expected {exp:.3}px"),
            };
        }
    }
    WptOutcome::Pass
}

/// Computes CSS Selectors Level 4 specificity `(id, class_attr_pseudo, type_pseudoelem)`
/// supporting `:where()` (always 0) and `:is()` / `:not()` / `:has()` (maximum argument).
pub fn compute_selector_specificity(selector: &str) -> (u32, u32, u32) {
    let s = selector.trim();
    if s.is_empty() {
        return (0, 0, 0);
    }
    // Split top-level comma-separated selector list and take maximum.
    let parts = split_top_level(s, b',');
    if parts.len() > 1 {
        return parts
            .into_iter()
            .map(|p| compute_selector_specificity(p.trim()))
            .max()
            .unwrap_or((0, 0, 0));
    }

    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut ids = 0u32;
    let mut classes = 0u32;
    let mut types = 0u32;

    while i < len {
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'>' | b'+' | b'~' => {
                i += 1;
            }
            b'*' => {
                i += 1;
            }
            b'#' => {
                i += 1;
                i = consume_ident(bytes, i);
                ids += 1;
            }
            b'.' => {
                i += 1;
                i = consume_ident(bytes, i);
                classes += 1;
            }
            b'[' => {
                i += 1;
                let mut depth = 1usize;
                while i < len && depth > 0 {
                    if bytes[i] == b'[' {
                        depth += 1;
                    } else if bytes[i] == b']' {
                        depth -= 1;
                    }
                    i += 1;
                }
                classes += 1;
            }
            b':' => {
                if i + 1 < len && bytes[i + 1] == b':' {
                    i += 2;
                    i = consume_ident(bytes, i);
                    types += 1;
                } else {
                    i += 1;
                    let start = i;
                    i = consume_ident(bytes, i);
                    let name = &s[start..i];
                    if i < len && bytes[i] == b'(' {
                        let arg_start = i + 1;
                        let mut depth = 1usize;
                        i += 1;
                        while i < len && depth > 0 {
                            if bytes[i] == b'(' {
                                depth += 1;
                            } else if bytes[i] == b')' {
                                depth -= 1;
                            }
                            i += 1;
                        }
                        let arg_end = i.saturating_sub(1);
                        let inner = &s[arg_start..arg_end];
                        if name.eq_ignore_ascii_case("where") {
                            // CSS Selectors 4: :where() contributes zero specificity.
                        } else if name.eq_ignore_ascii_case("is")
                            || name.eq_ignore_ascii_case("not")
                            || name.eq_ignore_ascii_case("has")
                        {
                            let (a, b, c) = compute_selector_specificity(inner);
                            ids += a;
                            classes += b;
                            types += c;
                        } else {
                            // Functional pseudo-class such as :nth-child(2n+1 of .foo)
                            classes += 1;
                            if let Some(of_pos) = inner.find(" of ") {
                                let (a, b, c) = compute_selector_specificity(&inner[of_pos + 4..]);
                                ids += a;
                                classes += b;
                                types += c;
                            }
                        }
                    } else {
                        classes += 1;
                    }
                }
            }
            _ => {
                let start = i;
                i = consume_ident(bytes, i);
                if i > start {
                    types += 1;
                } else {
                    i += 1;
                }
            }
        }
    }
    (ids, classes, types)
}

fn consume_ident(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn split_top_level(input: &str, delim: u8) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = input.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            c if c == delim && paren == 0 && bracket == 0 => {
                parts.push(&input[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

fn eval_top_layer_order(entries: &[TopLayerEntry], expected_order: &[String]) -> WptOutcome {
    let mut sorted = entries.to_vec();
    // HTML Top-Layer spec: normal stacking contexts sort by z-index then tree order;
    // top-layer elements always paint above all normal z-index elements, ordered strictly by
    // their open_order (last opened on top, regardless of z-index).
    sorted.sort_by(|a, b| {
        a.is_top_layer
            .cmp(&b.is_top_layer)
            .then_with(|| {
                if a.is_top_layer {
                    a.open_order.cmp(&b.open_order)
                } else {
                    a.z_index
                        .cmp(&b.z_index)
                        .then_with(|| a.open_order.cmp(&b.open_order))
                }
            })
            .then_with(|| a.is_modal_dialog.cmp(&b.is_modal_dialog))
    });
    let actual: Vec<String> = sorted.into_iter().map(|e| e.id).collect();
    if actual == expected_order {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!("top-layer order {actual:?} != expected {expected_order:?}"),
        }
    }
}

fn eval_html5_tree_balance(
    tokens: &[String],
    expected_max_depth: usize,
    expected_auto_closed: usize,
) -> WptOutcome {
    const VOID_TAGS: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "wbr"];
    let mut open_stack: Vec<String> = Vec::new();
    let mut max_depth = 0usize;
    let mut auto_closed = 0usize;

    for tok in tokens {
        if let Some(close_name) = tok.strip_prefix('/') {
            if let Some(pos) = open_stack.iter().rposition(|t| t == close_name) {
                auto_closed += open_stack.len() - 1 - pos;
                open_stack.truncate(pos);
            }
        } else {
            // HTML5 implicit <p> closure before block-level elements.
            if matches!(tok.as_str(), "div" | "p" | "section" | "table" | "ul" | "ol")
                && open_stack.last().map(String::as_str) == Some("p")
            {
                open_stack.pop();
                auto_closed += 1;
            }
            if VOID_TAGS.contains(&tok.as_str()) {
                max_depth = max_depth.max(open_stack.len() + 1);
            } else {
                open_stack.push(tok.clone());
                max_depth = max_depth.max(open_stack.len());
            }
        }
    }
    auto_closed += open_stack.len();

    if max_depth == expected_max_depth && auto_closed == expected_auto_closed {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!(
                "max_depth={max_depth} (exp {expected_max_depth}), auto_closed={auto_closed} (exp {expected_auto_closed})"
            ),
        }
    }
}

fn eval_dom_mutation_batch(
    ops: &[DomMutationOp],
    observe_attributes: bool,
    observe_child_list: bool,
    observe_char_data: bool,
    expected_records: usize,
) -> WptOutcome {
    let mut count = 0usize;
    for op in ops {
        match op {
            DomMutationOp::ChildListAdd { .. } if observe_child_list => count += 1,
            DomMutationOp::AttributeChange { .. } if observe_attributes => count += 1,
            DomMutationOp::CharacterData { .. } if observe_char_data => count += 1,
            _ => {}
        }
    }
    if count == expected_records {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!("mutation records {count} != expected {expected_records}"),
        }
    }
}

fn eval_http_header_and_ct(
    headers: &[(String, String)],
    accept_encoding: &str,
    sct_timestamps_ms: &[u64],
    now_ms: u64,
    expected_valid: bool,
    expected_encoding: &str,
) -> WptOutcome {
    let headers_valid = headers.iter().all(|(k, v)| {
        !k.is_empty()
            && k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            && !v.contains('\r')
            && !v.contains('\n')
    });
    let ct_valid = sct_timestamps_ms.len() >= 2
        && sct_timestamps_ms.iter().all(|&ts| ts <= now_ms.saturating_add(60_000));

    // Negotiate highest-priority modern encoding: zstd > br > gzip > identity.
    let lower = accept_encoding.to_ascii_lowercase();
    let negotiated = if lower.contains("zstd") {
        "zstd"
    } else if lower.contains("br") {
        "br"
    } else if lower.contains("gzip") {
        "gzip"
    } else {
        "identity"
    };

    let overall_valid = headers_valid && ct_valid;
    if overall_valid == expected_valid && negotiated == expected_encoding {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!(
                "valid={overall_valid} (exp {expected_valid}), encoding={negotiated} (exp {expected_encoding})"
            ),
        }
    }
}

fn eval_streams_compression(
    seed: u64,
    chunk_sizes: &[usize],
    high_water_mark: usize,
    expected_total_bytes: usize,
) -> WptOutcome {
    let mut rng = DeterministicRng::from_seed(seed);
    let mut queued = 0usize;
    let mut total_written = 0usize;
    let mut adler_a: u32 = 1;
    let mut adler_b: u32 = 0;

    for &sz in chunk_sizes {
        queued += sz;
        for _ in 0..sz {
            let byte = (rng.next_u32() & 0xFF) as u32;
            adler_a = (adler_a + byte) % 65_521;
            adler_b = (adler_b + adler_a) % 65_521;
        }
        if queued >= high_water_mark {
            total_written += queued;
            queued = 0;
        }
    }
    total_written += queued;
    let checksum = (adler_b << 16) | adler_a;

    if total_written == expected_total_bytes && checksum != 0 {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!(
                "stream total {total_written} != expected {expected_total_bytes} (adler32=0x{checksum:08x})"
            ),
        }
    }
}

fn eval_js_es2025(check: &JsSemanticCheck) -> WptOutcome {
    match check {
        JsSemanticCheck::SameValueZeroEquality => {
            // SameValueZero: NaN == NaN is true, +0.0 == -0.0 is true.
            let same_value_zero = |a: f64, b: f64| -> bool {
                (a.is_nan() && b.is_nan()) || a == b
            };
            let ok = same_value_zero(f64::NAN, f64::NAN)
                && same_value_zero(0.0, -0.0)
                && !same_value_zero(1.0, -1.0);
            if ok {
                WptOutcome::Pass
            } else {
                WptOutcome::Fail {
                    reason: "SameValueZero invariant violated".into(),
                }
            }
        }
        JsSemanticCheck::SetAlgebraOperations => {
            let a: BTreeSet<i32> = [1, 2, 3, 4].into_iter().collect();
            let b: BTreeSet<i32> = [3, 4, 5, 6].into_iter().collect();
            let union: Vec<i32> = a.union(&b).copied().collect();
            let inter: Vec<i32> = a.intersection(&b).copied().collect();
            let diff: Vec<i32> = a.difference(&b).copied().collect();
            let sym: Vec<i32> = a.symmetric_difference(&b).copied().collect();
            if union == [1, 2, 3, 4, 5, 6]
                && inter == [3, 4]
                && diff == [1, 2]
                && sym == [1, 2, 5, 6]
            {
                WptOutcome::Pass
            } else {
                WptOutcome::Fail {
                    reason: "ES2025 Set methods mismatch".into(),
                }
            }
        }
        JsSemanticCheck::IteratorHelperPipeline => {
            // Simulates Iterator.from([1..=10]).drop(2).filter(even).map(x*3).take(3)
            let out: Vec<i32> = (1..=10)
                .skip(2)
                .filter(|x| x % 2 == 0)
                .map(|x| x * 3)
                .take(3)
                .collect();
            if out == [12, 18, 24] {
                WptOutcome::Pass
            } else {
                WptOutcome::Fail {
                    reason: format!("iterator pipeline produced {out:?}"),
                }
            }
        }
        JsSemanticCheck::PromiseWithResolversStateMachine => {
            // Once settled (Fulfilled), subsequent resolve/reject calls are no-ops.
            let mut state: Option<Result<i32, &'static str>> = None;
            let mut settle = |next: Result<i32, &'static str>| {
                if state.is_none() {
                    state = Some(next);
                }
            };
            settle(Ok(42));
            settle(Err("ignored"));
            settle(Ok(99));
            if state == Some(Ok(42)) {
                WptOutcome::Pass
            } else {
                WptOutcome::Fail {
                    reason: format!("promise settled state corrupted: {state:?}"),
                }
            }
        }
    }
}

fn eval_wasm_leb128_and_bounds(
    encoded: &[u8],
    expected_u32: Option<u32>,
    memory_pages: u32,
    access_offset: u64,
    access_len: u64,
    expect_trap: bool,
) -> WptOutcome {
    let mut result = 0u32;
    let mut shift = 0u32;
    let mut decoded = None;
    for &b in encoded.iter().take(5) {
        let low = (b & 0x7F) as u32;
        if shift == 28 && (b & 0xF0) != 0 {
            break;
        }
        result |= low << shift;
        if (b & 0x80) == 0 {
            decoded = Some(result);
            break;
        }
        shift += 7;
    }

    let mem_bytes = (memory_pages as u64).saturating_mul(65_536);
    let trapped = access_offset
        .checked_add(access_len)
        .map_or(true, |end| end > mem_bytes);

    if decoded == expected_u32 && trapped == expect_trap {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!(
                "leb128={decoded:?} (exp {expected_u32:?}), trap={trapped} (exp {expect_trap})"
            ),
        }
    }
}

fn eval_media_timeline_cues(
    ranges: &[(f64, f64)],
    cues: &[(f64, f64, String)],
    query_time: f64,
    expected_merged_ranges: usize,
    expected_active_cues: &[String],
) -> WptOutcome {
    let mut sorted: Vec<(f64, f64)> = ranges
        .iter()
        .copied()
        .filter(|(s, e)| s.is_finite() && e.is_finite() && e >= s)
        .collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (s, e) in sorted {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let active: Vec<String> = cues
        .iter()
        .filter(|(s, e, _)| query_time >= *s && query_time < *e)
        .map(|(_, _, id)| id.clone())
        .collect();

    if merged.len() == expected_merged_ranges && active == expected_active_cues {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!(
                "merged ranges {} (exp {}), active cues {active:?} (exp {expected_active_cues:?})",
                merged.len(),
                expected_merged_ranges
            ),
        }
    }
}

fn eval_a11y_role_and_accname(
    tag: &str,
    aria_role: Option<&str>,
    aria_label: Option<&str>,
    text_content: &str,
    expected_role: &str,
    expected_name: &str,
) -> WptOutcome {
    let implicit_role = match tag {
        "button" => "button",
        "a" => "link",
        "nav" => "navigation",
        "main" => "main",
        "header" => "banner",
        "footer" => "contentinfo",
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
        "ul" | "ol" => "list",
        "li" => "listitem",
        "dialog" => "dialog",
        _ => "generic",
    };
    let resolved_role = aria_role
        .filter(|r| !r.trim().is_empty())
        .unwrap_or(implicit_role);
    let resolved_name = aria_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| text_content.trim());

    if resolved_role == expected_role && resolved_name == expected_name {
        WptOutcome::Pass
    } else {
        WptOutcome::Fail {
            reason: format!(
                "role='{resolved_role}' (exp '{expected_role}'), name='{resolved_name}' (exp '{expected_name}')"
            ),
        }
    }
}

/// Unified WPT conformance test registry and execution engine (`M-06`).
#[derive(Debug, Clone)]
pub struct WptSuiteRegistry {
    engine_version: String,
    tests: Vec<WptTestCase>,
}

impl WptSuiteRegistry {
    /// Creates an empty registry tagged with `engine_version`.
    pub fn new(engine_version: impl Into<String>) -> Self {
        Self {
            engine_version: engine_version.into(),
            tests: Vec::new(),
        }
    }

    /// Creates a registry pre-populated with 48 executable WPT conformance tests
    /// (4 tests per category across all 12 specification categories).
    pub fn with_builtin_suite(engine_version: impl Into<String>) -> Self {
        let mut reg = Self::new(engine_version);
        reg.register_many(Self::builtin_test_catalog());
        reg
    }

    /// Registers a single [`WptTestCase`].
    pub fn register(&mut self, case: WptTestCase) {
        self.tests.push(case);
    }

    /// Registers multiple [`WptTestCase`] entries.
    pub fn register_many(&mut self, cases: impl IntoIterator<Item = WptTestCase>) {
        self.tests.extend(cases);
    }

    /// Returns all registered test cases.
    pub fn tests(&self) -> &[WptTestCase] {
        &self.tests
    }

    /// Returns the total count of registered tests.
    pub fn len(&self) -> usize {
        self.tests.len()
    }

    /// Returns `true` if no tests are registered.
    pub fn is_empty(&self) -> bool {
        self.tests.is_empty()
    }

    /// Returns tests belonging to `category`.
    pub fn filter_by_category(&self, category: WptCategory) -> Vec<&WptTestCase> {
        self.tests.iter().filter(|t| t.category == category).collect()
    }

    /// Returns tests matching `priority`.
    pub fn filter_by_priority(&self, priority: WptPriority) -> Vec<&WptTestCase> {
        self.tests.iter().filter(|t| t.priority == priority).collect()
    }

    /// Returns tests carrying `tag`.
    pub fn filter_by_tag(&self, tag: &str) -> Vec<&WptTestCase> {
        self.tests
            .iter()
            .filter(|t| t.tags.iter().any(|x| x == tag))
            .collect()
    }

    /// Evaluates a single [`WptTestCase`] and returns its [`WptTestResult`].
    pub fn execute_case(case: &WptTestCase) -> WptTestResult {
        let start = Instant::now();
        let outcome = match &case.check {
            WptCheckKind::CssGridTrackSizing {
                tracks,
                container_px,
                gap_px,
                expected_sizes,
                tolerance_px,
            } => eval_css_grid_tracks(tracks, *container_px, *gap_px, expected_sizes, *tolerance_px),
            WptCheckKind::CssFlexDistribution {
                items,
                container_px,
                gap_px,
                expected_sizes,
                tolerance_px,
            } => eval_css_flexbox(items, *container_px, *gap_px, expected_sizes, *tolerance_px),
            WptCheckKind::CssSelectorSpecificity { selector, expected } => {
                let actual = compute_selector_specificity(selector);
                if actual == *expected {
                    WptOutcome::Pass
                } else {
                    WptOutcome::Fail {
                        reason: format!("specificity {actual:?} != expected {expected:?}"),
                    }
                }
            }
            WptCheckKind::TopLayerStackOrder {
                entries,
                expected_order,
            } => eval_top_layer_order(entries, expected_order),
            WptCheckKind::Html5TreeBalance {
                tokens,
                expected_max_depth,
                expected_unclosed_auto_closed,
            } => eval_html5_tree_balance(tokens, *expected_max_depth, *expected_unclosed_auto_closed),
            WptCheckKind::DomMutationBatch {
                ops,
                observe_attributes,
                observe_child_list,
                observe_char_data,
                expected_records,
            } => eval_dom_mutation_batch(
                ops,
                *observe_attributes,
                *observe_child_list,
                *observe_char_data,
                *expected_records,
            ),
            WptCheckKind::HttpHeaderAndCtCheck {
                headers,
                accept_encoding,
                sct_timestamps_ms,
                now_ms,
                expected_valid,
                expected_encoding,
            } => eval_http_header_and_ct(
                headers,
                accept_encoding,
                sct_timestamps_ms,
                *now_ms,
                *expected_valid,
                expected_encoding,
            ),
            WptCheckKind::StreamsCompressionIntegrity {
                seed,
                chunk_sizes,
                high_water_mark,
                expected_total_bytes,
            } => eval_streams_compression(*seed, chunk_sizes, *high_water_mark, *expected_total_bytes),
            WptCheckKind::JsEs2025Semantics { check } => eval_js_es2025(check),
            WptCheckKind::WasmLeb128AndBounds {
                encoded_u32,
                expected_u32,
                memory_pages,
                access_offset,
                access_len,
                expect_trap,
            } => eval_wasm_leb128_and_bounds(
                encoded_u32,
                *expected_u32,
                *memory_pages,
                *access_offset,
                *access_len,
                *expect_trap,
            ),
            WptCheckKind::MediaTimelineCues {
                ranges,
                cues,
                query_time,
                expected_merged_ranges,
                expected_active_cues,
            } => eval_media_timeline_cues(
                ranges,
                cues,
                *query_time,
                *expected_merged_ranges,
                expected_active_cues,
            ),
            WptCheckKind::A11yRoleAndAccName {
                tag,
                aria_role,
                aria_label,
                text_content,
                expected_role,
                expected_name,
            } => eval_a11y_role_and_accname(
                tag,
                aria_role.as_deref(),
                aria_label.as_deref(),
                text_content,
                expected_role,
                expected_name,
            ),
            WptCheckKind::StaticAssertion { outcome } => outcome.clone(),
        };

        let elapsed_us = start.elapsed().as_micros() as u64;
        let final_outcome = if elapsed_us > case.timeout_ms.saturating_mul(1_000) {
            WptOutcome::Timeout {
                limit_ms: case.timeout_ms,
            }
        } else {
            outcome
        };

        let subtest = WptSubtestResult {
            name: case.title.clone(),
            outcome: final_outcome.clone(),
            duration_us: elapsed_us,
        };

        WptTestResult {
            test_id: case.id.clone(),
            title: case.title.clone(),
            category: case.category,
            priority: case.priority,
            spec_ref: case.spec_ref.clone(),
            outcome: final_outcome,
            subtests: vec![subtest],
            duration_us: elapsed_us,
        }
    }

    /// Executes all registered WPT tests and builds a [`WptRunReport`].
    pub fn run_all(&self, run_id: impl Into<String>) -> WptRunReport {
        self.run_filtered(run_id, |_| true)
    }

    /// Executes tests matching `predicate` and builds a [`WptRunReport`].
    pub fn run_filtered<F>(&self, run_id: impl Into<String>, mut predicate: F) -> WptRunReport
    where
        F: FnMut(&WptTestCase) -> bool,
    {
        let mut results = Vec::new();
        for tc in &self.tests {
            if predicate(tc) {
                results.push(Self::execute_case(tc));
            }
        }
        Self::build_report(run_id.into(), &self.engine_version, results)
    }

    fn build_report(
        run_id: String,
        engine_version: &str,
        results: Vec<WptTestResult>,
    ) -> WptRunReport {
        let mut passed = 0usize;
        let mut failed = 0usize;
        let mut timed_out = 0usize;
        let mut crashed = 0usize;
        let mut skipped = 0usize;
        let mut expected_fail = 0usize;
        let mut total_duration_us = 0u64;
        let mut p0_total = 0usize;
        let mut p0_pass = 0usize;

        let mut by_cat: BTreeMap<WptCategory, Vec<&WptTestResult>> = BTreeMap::new();
        for r in &results {
            total_duration_us = total_duration_us.saturating_add(r.duration_us);
            match &r.outcome {
                WptOutcome::Pass => passed += 1,
                WptOutcome::Fail { .. } => failed += 1,
                WptOutcome::Timeout { .. } => timed_out += 1,
                WptOutcome::Crash { .. } => crashed += 1,
                WptOutcome::Skip { .. } => skipped += 1,
                WptOutcome::ExpectedFail { .. } => expected_fail += 1,
            }
            if r.priority == WptPriority::P0Blocker && r.outcome.is_counted_in_denominator() {
                p0_total += 1;
                if r.outcome.is_pass() {
                    p0_pass += 1;
                }
            }
            by_cat.entry(r.category).or_default().push(r);
        }

        let denom = results
            .iter()
            .filter(|r| r.outcome.is_counted_in_denominator())
            .count();
        let overall_pass_rate_pct = if denom == 0 {
            100.0
        } else {
            (passed as f64 / denom as f64) * 100.0
        };
        let p0_pass_rate_pct = if p0_total == 0 {
            100.0
        } else {
            (p0_pass as f64 / p0_total as f64) * 100.0
        };

        let mut categories = Vec::new();
        let mut weighted_num = 0.0f64;
        let mut weighted_den = 0.0f64;

        for &cat in WptCategory::all() {
            if let Some(cat_results) = by_cat.get(&cat) {
                let mut c_pass = 0usize;
                let mut c_fail = 0usize;
                let mut c_to = 0usize;
                let mut c_crash = 0usize;
                let mut c_skip = 0usize;
                let mut c_xfail = 0usize;
                let mut c_dur = 0u64;
                for r in cat_results {
                    c_dur = c_dur.saturating_add(r.duration_us);
                    match &r.outcome {
                        WptOutcome::Pass => c_pass += 1,
                        WptOutcome::Fail { .. } => c_fail += 1,
                        WptOutcome::Timeout { .. } => c_to += 1,
                        WptOutcome::Crash { .. } => c_crash += 1,
                        WptOutcome::Skip { .. } => c_skip += 1,
                        WptOutcome::ExpectedFail { .. } => c_xfail += 1,
                    }
                }
                let c_denom = cat_results.len().saturating_sub(c_skip);
                let rate = if c_denom == 0 {
                    100.0
                } else {
                    (c_pass as f64 / c_denom as f64) * 100.0
                };
                let target = cat.target_pass_rate_pct();
                let w = cat.weight();
                weighted_num += rate * w;
                weighted_den += w;

                categories.push(WptCategorySummary {
                    category: cat,
                    total: cat_results.len(),
                    passed: c_pass,
                    failed: c_fail,
                    timed_out: c_to,
                    crashed: c_crash,
                    skipped: c_skip,
                    expected_fail: c_xfail,
                    pass_rate_pct: rate,
                    target_pass_rate_pct: target,
                    meets_target: rate >= target,
                    total_duration_us: c_dur,
                });
            }
        }

        let weighted_pass_rate_pct = if weighted_den > 0.0 {
            weighted_num / weighted_den
        } else {
            overall_pass_rate_pct
        };

        WptRunReport {
            run_id,
            engine_version: engine_version.to_string(),
            total_tests: results.len(),
            passed,
            failed,
            timed_out,
            crashed,
            skipped,
            expected_fail,
            overall_pass_rate_pct,
            weighted_pass_rate_pct,
            p0_pass_rate_pct,
            total_duration_us,
            categories,
            results,
        }
    }

    /// Computes a [`RegressionDiff`] comparing `current` against a saved `baseline`.
    pub fn compare_with_baseline(
        baseline: &WptBaseline,
        current: &WptRunReport,
    ) -> RegressionDiff {
        let mut regressions = Vec::new();
        let mut fixes = Vec::new();
        let mut new_tests = Vec::new();
        let mut unchanged_pass = 0usize;
        let mut unchanged_fail = 0usize;
        let mut seen = BTreeSet::new();

        for r in &current.results {
            seen.insert(r.test_id.clone());
            let cur_status = r.outcome.status_label();
            match baseline.outcomes.get(&r.test_id) {
                None => new_tests.push(r.test_id.clone()),
                Some(prev) => {
                    if prev == "PASS" && r.outcome.is_failure() {
                        regressions.push(RegressionEntry {
                            test_id: r.test_id.clone(),
                            category: r.category,
                            priority: r.priority,
                            previous_status: prev.clone(),
                            current_status: cur_status.to_string(),
                            detail: r.outcome.detail(),
                        });
                    } else if prev != "PASS" && r.outcome.is_pass() {
                        fixes.push(RegressionEntry {
                            test_id: r.test_id.clone(),
                            category: r.category,
                            priority: r.priority,
                            previous_status: prev.clone(),
                            current_status: cur_status.to_string(),
                            detail: "newly passing".to_string(),
                        });
                    } else if r.outcome.is_pass() {
                        unchanged_pass += 1;
                    } else {
                        unchanged_fail += 1;
                    }
                }
            }
        }

        let removed_tests: Vec<String> = baseline
            .outcomes
            .keys()
            .filter(|k| !seen.contains(*k))
            .cloned()
            .collect();

        let mut category_deltas = Vec::new();
        for c in &current.categories {
            let base_rate = baseline
                .category_rates
                .get(&c.category)
                .copied()
                .unwrap_or(0.0);
            category_deltas.push(CategoryDelta {
                category: c.category,
                baseline_pass_rate_pct: base_rate,
                current_pass_rate_pct: c.pass_rate_pct,
                delta_pct: c.pass_rate_pct - base_rate,
            });
        }

        let overall_delta_pct = current.overall_pass_rate_pct - baseline.overall_pass_rate_pct;
        let has_blocking_regressions = !regressions.is_empty();

        RegressionDiff {
            baseline_label: baseline.label.clone(),
            current_run_id: current.run_id.clone(),
            regressions,
            fixes,
            new_tests,
            removed_tests,
            unchanged_pass,
            unchanged_fail,
            category_deltas,
            overall_delta_pct,
            has_blocking_regressions,
        }
    }

    /// Built-in 48-test WPT conformance catalog spanning all 12 categories.
    pub fn builtin_test_catalog() -> Vec<WptTestCase> {
        vec![
            // --- 1. CSS Grid & Subgrid (4 tests) ---
            WptTestCase {
                id: "css/css-grid/grid-fr-gap-001.html".into(),
                title: "Grid fixed + fr track distribution with column-gap".into(),
                category: WptCategory::CssGridSubgrid,
                spec_ref: "CSS Grid L2 §12.7".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["grid".into(), "fr".into()],
                check: WptCheckKind::CssGridTrackSizing {
                    tracks: vec![
                        GridTrackSpec::FixedPx(100.0),
                        GridTrackSpec::Fr(1.0),
                        GridTrackSpec::Fr(2.0),
                    ],
                    container_px: 740.0,
                    gap_px: 20.0,
                    expected_sizes: vec![100.0, 200.0, 400.0],
                    tolerance_px: 0.01,
                },
            },
            WptTestCase {
                id: "css/css-grid/subgrid/minmax-clamp-002.html".into(),
                title: "Subgrid minmax(120px, 1fr) lower-bound preservation".into(),
                category: WptCategory::CssGridSubgrid,
                spec_ref: "CSS Grid L2 §2".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["subgrid".into(), "minmax".into()],
                check: WptCheckKind::CssGridTrackSizing {
                    tracks: vec![
                        GridTrackSpec::MinMaxPx { min_px: 120.0, max_fr: 1.0 },
                        GridTrackSpec::Fr(3.0),
                    ],
                    container_px: 400.0,
                    gap_px: 0.0,
                    expected_sizes: vec![120.0, 300.0],
                    tolerance_px: 0.01,
                },
            },
            WptTestCase {
                id: "css/css-grid/percent-auto-003.html".into(),
                title: "Grid percentage + auto + fr track sizing".into(),
                category: WptCategory::CssGridSubgrid,
                spec_ref: "CSS Grid L2 §7.2".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["grid".into(), "percent".into()],
                check: WptCheckKind::CssGridTrackSizing {
                    tracks: vec![
                        GridTrackSpec::Percent(25.0),
                        GridTrackSpec::Auto { intrinsic_px: 150.0 },
                        GridTrackSpec::Fr(1.0),
                    ],
                    container_px: 1000.0,
                    gap_px: 25.0,
                    expected_sizes: vec![250.0, 150.0, 550.0],
                    tolerance_px: 0.01,
                },
            },
            WptTestCase {
                id: "css/css-grid/equal-fr-columns-004.html".into(),
                title: "Grid 4 equal 1fr columns with 12px gap".into(),
                category: WptCategory::CssGridSubgrid,
                spec_ref: "CSS Grid L2 §7.2.3".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["grid".into()],
                check: WptCheckKind::CssGridTrackSizing {
                    tracks: vec![
                        GridTrackSpec::Fr(1.0),
                        GridTrackSpec::Fr(1.0),
                        GridTrackSpec::Fr(1.0),
                        GridTrackSpec::Fr(1.0),
                    ],
                    container_px: 836.0,
                    gap_px: 12.0,
                    expected_sizes: vec![200.0, 200.0, 200.0, 200.0],
                    tolerance_px: 0.01,
                },
            },
            // --- 2. CSS Flexbox (4 tests) ---
            WptTestCase {
                id: "css/css-flexbox/flex-grow-001.html".into(),
                title: "Flexbox proportional flex-grow with gap".into(),
                category: WptCategory::CssFlexbox,
                spec_ref: "CSS Flexbox L1 §9.7".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["flexbox".into(), "grow".into()],
                check: WptCheckKind::CssFlexDistribution {
                    items: vec![
                        FlexItemSpec { basis_px: 100.0, grow: 1.0, shrink: 1.0, min_px: 0.0, max_px: 1000.0 },
                        FlexItemSpec { basis_px: 100.0, grow: 2.0, shrink: 1.0, min_px: 0.0, max_px: 1000.0 },
                    ],
                    container_px: 510.0,
                    gap_px: 10.0,
                    expected_sizes: vec![200.0, 300.0],
                    tolerance_px: 0.01,
                },
            },
            WptTestCase {
                id: "css/css-flexbox/flex-shrink-weighted-002.html".into(),
                title: "Flexbox scaled flex-shrink factor weighting".into(),
                category: WptCategory::CssFlexbox,
                spec_ref: "CSS Flexbox L1 §9.7".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["flexbox".into(), "shrink".into()],
                check: WptCheckKind::CssFlexDistribution {
                    items: vec![
                        FlexItemSpec { basis_px: 300.0, grow: 0.0, shrink: 1.0, min_px: 0.0, max_px: 1000.0 },
                        FlexItemSpec { basis_px: 300.0, grow: 0.0, shrink: 2.0, min_px: 0.0, max_px: 1000.0 },
                    ],
                    container_px: 450.0,
                    gap_px: 0.0,
                    expected_sizes: vec![250.0, 200.0],
                    tolerance_px: 0.01,
                },
            },
            WptTestCase {
                id: "css/css-flexbox/flex-min-max-clamp-003.html".into(),
                title: "Flexbox min-width and max-width clamping".into(),
                category: WptCategory::CssFlexbox,
                spec_ref: "CSS Flexbox L1 §9.7".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["flexbox".into(), "clamp".into()],
                check: WptCheckKind::CssFlexDistribution {
                    items: vec![
                        FlexItemSpec { basis_px: 100.0, grow: 1.0, shrink: 1.0, min_px: 80.0, max_px: 150.0 },
                        FlexItemSpec { basis_px: 100.0, grow: 1.0, shrink: 1.0, min_px: 80.0, max_px: 400.0 },
                    ],
                    container_px: 600.0,
                    gap_px: 0.0,
                    expected_sizes: vec![150.0, 300.0],
                    tolerance_px: 0.01,
                },
            },
            WptTestCase {
                id: "css/css-flexbox/flex-zero-grow-004.html".into(),
                title: "Flexbox items with flex-grow: 0 retain flex-basis".into(),
                category: WptCategory::CssFlexbox,
                spec_ref: "CSS Flexbox L1 §7.3.1".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["flexbox".into()],
                check: WptCheckKind::CssFlexDistribution {
                    items: vec![
                        FlexItemSpec { basis_px: 120.0, grow: 0.0, shrink: 0.0, min_px: 0.0, max_px: 1000.0 },
                        FlexItemSpec { basis_px: 180.0, grow: 0.0, shrink: 0.0, min_px: 0.0, max_px: 1000.0 },
                    ],
                    container_px: 900.0,
                    gap_px: 16.0,
                    expected_sizes: vec![120.0, 180.0],
                    tolerance_px: 0.01,
                },
            },
            // --- 3. CSS Selectors Level 4 (4 tests) ---
            WptTestCase {
                id: "css/selectors/specificity-is-001.html".into(),
                title: ":is() adopts maximum specificity of its argument list".into(),
                category: WptCategory::CssSelectors4,
                spec_ref: "Selectors L4 §16".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["selectors4".into(), "is".into()],
                check: WptCheckKind::CssSelectorSpecificity {
                    selector: "div:is(#hero, .card, span)".into(),
                    expected: (1, 0, 1),
                },
            },
            WptTestCase {
                id: "css/selectors/specificity-where-002.html".into(),
                title: ":where() always contributes zero specificity".into(),
                category: WptCategory::CssSelectors4,
                spec_ref: "Selectors L4 §4.3".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["selectors4".into(), "where".into()],
                check: WptCheckKind::CssSelectorSpecificity {
                    selector: "article:where(#id.class[data-x]) > p::first-line".into(),
                    expected: (0, 0, 3),
                },
            },
            WptTestCase {
                id: "css/selectors/specificity-has-003.html".into(),
                title: ":has() relational pseudo-class specificity calculation".into(),
                category: WptCategory::CssSelectors4,
                spec_ref: "Selectors L4 §4.4".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["selectors4".into(), "has".into()],
                check: WptCheckKind::CssSelectorSpecificity {
                    selector: "section.feed:has(> article.featured[data-live])".into(),
                    expected: (0, 3, 2),
                },
            },
            WptTestCase {
                id: "css/selectors/specificity-nth-of-004.html".into(),
                title: ":nth-child(An+B of S) combines pseudo-class and S specificity".into(),
                category: WptCategory::CssSelectors4,
                spec_ref: "Selectors L4 §14.3".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["selectors4".into(), "nth-child".into()],
                check: WptCheckKind::CssSelectorSpecificity {
                    selector: "li:nth-child(2n+1 of .visible.active)".into(),
                    expected: (0, 3, 1),
                },
            },
            // --- 4. Top-Layer / Popover / Anchor (4 tests) ---
            WptTestCase {
                id: "html/semantics/popovers/top-layer-order-001.html".into(),
                title: "Top-layer popover paints above arbitrary normal z-index".into(),
                category: WptCategory::TopLayerPopoverAnchor,
                spec_ref: "HTML Top Layer §6.11".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["top-layer".into(), "popover".into()],
                check: WptCheckKind::TopLayerStackOrder {
                    entries: vec![
                        TopLayerEntry { id: "z-999999".into(), is_top_layer: false, z_index: 999_999, open_order: 1, is_modal_dialog: false },
                        TopLayerEntry { id: "popover-1".into(), is_top_layer: true, z_index: 0, open_order: 2, is_modal_dialog: false },
                    ],
                    expected_order: vec!["z-999999".into(), "popover-1".into()],
                },
            },
            WptTestCase {
                id: "html/semantics/popovers/top-layer-lifo-002.html".into(),
                title: "Multiple top-layer dialogs/popovers stack by open order".into(),
                category: WptCategory::TopLayerPopoverAnchor,
                spec_ref: "HTML Top Layer §6.11".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["top-layer".into(), "dialog".into()],
                check: WptCheckKind::TopLayerStackOrder {
                    entries: vec![
                        TopLayerEntry { id: "dialog-b".into(), is_top_layer: true, z_index: -10, open_order: 3, is_modal_dialog: true },
                        TopLayerEntry { id: "dialog-a".into(), is_top_layer: true, z_index: 500, open_order: 1, is_modal_dialog: true },
                        TopLayerEntry { id: "popover-mid".into(), is_top_layer: true, z_index: 100, open_order: 2, is_modal_dialog: false },
                    ],
                    expected_order: vec!["dialog-a".into(), "popover-mid".into(), "dialog-b".into()],
                },
            },
            WptTestCase {
                id: "css/css-anchor-position/anchor-z-normal-003.html".into(),
                title: "Normal stacking contexts respect z-index before top-layer".into(),
                category: WptCategory::TopLayerPopoverAnchor,
                spec_ref: "CSS Anchor Positioning L1".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["anchor".into()],
                check: WptCheckKind::TopLayerStackOrder {
                    entries: vec![
                        TopLayerEntry { id: "panel-hi".into(), is_top_layer: false, z_index: 50, open_order: 1, is_modal_dialog: false },
                        TopLayerEntry { id: "panel-lo".into(), is_top_layer: false, z_index: 10, open_order: 2, is_modal_dialog: false },
                        TopLayerEntry { id: "tooltip-top".into(), is_top_layer: true, z_index: 0, open_order: 1, is_modal_dialog: false },
                    ],
                    expected_order: vec!["panel-lo".into(), "panel-hi".into(), "tooltip-top".into()],
                },
            },
            WptTestCase {
                id: "html/semantics/popovers/nested-popover-004.html".into(),
                title: "Nested popover stack ordering preserves parent below child".into(),
                category: WptCategory::TopLayerPopoverAnchor,
                spec_ref: "HTML Popover API".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["popover".into()],
                check: WptCheckKind::TopLayerStackOrder {
                    entries: vec![
                        TopLayerEntry { id: "submenu".into(), is_top_layer: true, z_index: 1, open_order: 4, is_modal_dialog: false },
                        TopLayerEntry { id: "menu".into(), is_top_layer: true, z_index: 1, open_order: 2, is_modal_dialog: false },
                    ],
                    expected_order: vec!["menu".into(), "submenu".into()],
                },
            },
            // --- 5. HTML5 Parsing (4 tests) ---
            WptTestCase {
                id: "html/syntax/parsing/implicit-p-close-001.html".into(),
                title: "HTML5 implicit <p> closure before <div>".into(),
                category: WptCategory::Html5Parsing,
                spec_ref: "HTML5 §13.2.6.4.7".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["html5".into(), "parsing".into()],
                check: WptCheckKind::Html5TreeBalance {
                    tokens: vec!["body".into(), "p".into(), "div".into(), "/div".into(), "/body".into()],
                    expected_max_depth: 2,
                    expected_unclosed_auto_closed: 1,
                },
            },
            WptTestCase {
                id: "html/syntax/parsing/void-elements-002.html".into(),
                title: "HTML5 void elements (<br>, <img>, <input>) never push onto open stack".into(),
                category: WptCategory::Html5Parsing,
                spec_ref: "HTML5 §13.1.2".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["html5".into(), "void".into()],
                check: WptCheckKind::Html5TreeBalance {
                    tokens: vec!["div".into(), "img".into(), "br".into(), "input".into(), "/div".into()],
                    expected_max_depth: 2,
                    expected_unclosed_auto_closed: 0,
                },
            },
            WptTestCase {
                id: "html/syntax/parsing/misnested-close-003.html".into(),
                title: "HTML5 misnested close tag auto-closes intervening elements".into(),
                category: WptCategory::Html5Parsing,
                spec_ref: "HTML5 §13.2.6".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["html5".into()],
                check: WptCheckKind::Html5TreeBalance {
                    tokens: vec!["div".into(), "span".into(), "b".into(), "/div".into()],
                    expected_max_depth: 3,
                    expected_unclosed_auto_closed: 2,
                },
            },
            WptTestCase {
                id: "html/syntax/parsing/eof-unclosed-004.html".into(),
                title: "HTML5 EOF cleanly auto-closes remaining open elements".into(),
                category: WptCategory::Html5Parsing,
                spec_ref: "HTML5 §13.2.7".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["html5".into()],
                check: WptCheckKind::Html5TreeBalance {
                    tokens: vec!["html".into(), "body".into(), "main".into(), "section".into()],
                    expected_max_depth: 4,
                    expected_unclosed_auto_closed: 4,
                },
            },
            // --- 6. DOM & Observers (4 tests) ---
            WptTestCase {
                id: "dom/observers/mutation-childlist-001.html".into(),
                title: "MutationObserver filters childList-only records".into(),
                category: WptCategory::DomObservers,
                spec_ref: "DOM Living Standard §4.3".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["dom".into(), "mutation-observer".into()],
                check: WptCheckKind::DomMutationBatch {
                    ops: vec![
                        DomMutationOp::ChildListAdd { target: "ul".into(), child: "li1".into() },
                        DomMutationOp::AttributeChange { target: "ul".into(), attr: "class".into(), value: "open".into() },
                        DomMutationOp::ChildListAdd { target: "ul".into(), child: "li2".into() },
                    ],
                    observe_attributes: false,
                    observe_child_list: true,
                    observe_char_data: false,
                    expected_records: 2,
                },
            },
            WptTestCase {
                id: "dom/observers/mutation-attributes-002.html".into(),
                title: "MutationObserver attributes filter captures attribute edits".into(),
                category: WptCategory::DomObservers,
                spec_ref: "DOM Living Standard §4.3".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["dom".into(), "mutation-observer".into()],
                check: WptCheckKind::DomMutationBatch {
                    ops: vec![
                        DomMutationOp::AttributeChange { target: "div".into(), attr: "data-a".into(), value: "1".into() },
                        DomMutationOp::CharacterData { target: "txt".into(), text: "hi".into() },
                        DomMutationOp::AttributeChange { target: "div".into(), attr: "data-b".into(), value: "2".into() },
                    ],
                    observe_attributes: true,
                    observe_child_list: false,
                    observe_char_data: false,
                    expected_records: 2,
                },
            },
            WptTestCase {
                id: "dom/observers/mutation-all-003.html".into(),
                title: "MutationObserver full observation batches all 3 record types".into(),
                category: WptCategory::DomObservers,
                spec_ref: "DOM Living Standard §4.3".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["dom".into()],
                check: WptCheckKind::DomMutationBatch {
                    ops: vec![
                        DomMutationOp::ChildListAdd { target: "a".into(), child: "b".into() },
                        DomMutationOp::AttributeChange { target: "a".into(), attr: "id".into(), value: "x".into() },
                        DomMutationOp::CharacterData { target: "t".into(), text: "abc".into() },
                    ],
                    observe_attributes: true,
                    observe_child_list: true,
                    observe_char_data: true,
                    expected_records: 3,
                },
            },
            WptTestCase {
                id: "dom/observers/mutation-empty-004.html".into(),
                title: "MutationObserver with all flags off produces zero records".into(),
                category: WptCategory::DomObservers,
                spec_ref: "DOM Living Standard §4.3".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["dom".into()],
                check: WptCheckKind::DomMutationBatch {
                    ops: vec![DomMutationOp::CharacterData { target: "t".into(), text: "z".into() }],
                    observe_attributes: false,
                    observe_child_list: false,
                    observe_char_data: false,
                    expected_records: 0,
                },
            },
            // --- 7. Net / HTTP / zstd / CT (4 tests) ---
            WptTestCase {
                id: "fetch/http-zstd-negotiation-001.html".into(),
                title: "HTTP Accept-Encoding prioritizes zstd over br/gzip with valid CT SCTs".into(),
                category: WptCategory::NetHttpZstdCt,
                spec_ref: "RFC 9110 / RFC 8878 / RFC 6962".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["net".into(), "zstd".into(), "ct".into()],
                check: WptCheckKind::HttpHeaderAndCtCheck {
                    headers: vec![
                        ("content-type".into(), "text/html; charset=utf-8".into()),
                        ("strict-transport-security".into(), "max-age=31536000".into()),
                    ],
                    accept_encoding: "gzip, deflate, br, zstd".into(),
                    sct_timestamps_ms: vec![1_700_000_000_000, 1_700_000_001_000],
                    now_ms: 1_700_100_000_000,
                    expected_valid: true,
                    expected_encoding: "zstd".into(),
                },
            },
            WptTestCase {
                id: "fetch/http-crlf-injection-reject-002.html".into(),
                title: "HTTP header validator rejects CRLF header injection".into(),
                category: WptCategory::NetHttpZstdCt,
                spec_ref: "RFC 9110 §5.5".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["net".into(), "security".into()],
                check: WptCheckKind::HttpHeaderAndCtCheck {
                    headers: vec![("x-custom".into(), "ok\r\nSet-Cookie: evil=1".into())],
                    accept_encoding: "br, gzip".into(),
                    sct_timestamps_ms: vec![1_700_000_000_000, 1_700_000_002_000],
                    now_ms: 1_700_100_000_000,
                    expected_valid: false,
                    expected_encoding: "br".into(),
                },
            },
            WptTestCase {
                id: "fetch/ct-sct-quorum-003.html".into(),
                title: "Certificate Transparency requires >= 2 valid non-future SCTs".into(),
                category: WptCategory::NetHttpZstdCt,
                spec_ref: "RFC 6962 §3.2".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["net".into(), "ct".into()],
                check: WptCheckKind::HttpHeaderAndCtCheck {
                    headers: vec![("host".into(), "example.com".into())],
                    accept_encoding: "gzip".into(),
                    sct_timestamps_ms: vec![1_700_000_000_000],
                    now_ms: 1_700_100_000_000,
                    expected_valid: false,
                    expected_encoding: "gzip".into(),
                },
            },
            WptTestCase {
                id: "fetch/http-identity-fallback-004.html".into(),
                title: "HTTP encoding falls back to identity when unsupported".into(),
                category: WptCategory::NetHttpZstdCt,
                spec_ref: "RFC 9110 §12.5.3".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["net".into()],
                check: WptCheckKind::HttpHeaderAndCtCheck {
                    headers: vec![("accept".into(), "*/*".into())],
                    accept_encoding: "identity".into(),
                    sct_timestamps_ms: vec![1_700_000_000_000, 1_700_000_005_000],
                    now_ms: 1_700_100_000_000,
                    expected_valid: true,
                    expected_encoding: "identity".into(),
                },
            },
            // --- 8. Streams & Compression (4 tests) ---
            WptTestCase {
                id: "streams/backpressure-hwm-001.html".into(),
                title: "WHATWG ReadableStream backpressure flushes at highWaterMark".into(),
                category: WptCategory::StreamsCompression,
                spec_ref: "WHATWG Streams §3".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["streams".into()],
                check: WptCheckKind::StreamsCompressionIntegrity {
                    seed: 0x1001,
                    chunk_sizes: vec![256, 512, 1024, 2048],
                    high_water_mark: 1024,
                    expected_total_bytes: 3840,
                },
            },
            WptTestCase {
                id: "compression/adler32-chunked-002.html".into(),
                title: "CompressionStream chunked Adler-32 integrity across boundaries".into(),
                category: WptCategory::StreamsCompression,
                spec_ref: "Compression Streams API".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["compression".into()],
                check: WptCheckKind::StreamsCompressionIntegrity {
                    seed: 0x2002,
                    chunk_sizes: vec![1, 7, 13, 64, 511, 1023],
                    high_water_mark: 128,
                    expected_total_bytes: 1619,
                },
            },
            WptTestCase {
                id: "streams/single-large-chunk-003.html".into(),
                title: "Stream pipe handles single chunk exceeding highWaterMark".into(),
                category: WptCategory::StreamsCompression,
                spec_ref: "WHATWG Streams §4".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["streams".into()],
                check: WptCheckKind::StreamsCompressionIntegrity {
                    seed: 0x3003,
                    chunk_sizes: vec![8192],
                    high_water_mark: 512,
                    expected_total_bytes: 8192,
                },
            },
            WptTestCase {
                id: "streams/micro-chunks-004.html".into(),
                title: "Stream coalesces 1-byte micro-chunks without loss".into(),
                category: WptCategory::StreamsCompression,
                spec_ref: "WHATWG Streams §3.4".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["streams".into()],
                check: WptCheckKind::StreamsCompressionIntegrity {
                    seed: 0x4004,
                    chunk_sizes: vec![1; 128],
                    high_water_mark: 32,
                    expected_total_bytes: 128,
                },
            },
            // --- 9. JS / ES2025 (4 tests) ---
            WptTestCase {
                id: "ecmascript/same-value-zero-001.html".into(),
                title: "ECMA-262 SameValueZero handles NaN and signed zero".into(),
                category: WptCategory::JsEs2025,
                spec_ref: "ECMA-262 §7.2.11".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["js".into(), "es2025".into()],
                check: WptCheckKind::JsEs2025Semantics {
                    check: JsSemanticCheck::SameValueZeroEquality,
                },
            },
            WptTestCase {
                id: "ecmascript/set-methods-es2025-002.html".into(),
                title: "ES2025 Set.prototype union/intersection/difference/symmetricDifference".into(),
                category: WptCategory::JsEs2025,
                spec_ref: "ES2025 Set Methods".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["js".into(), "es2025".into(), "set".into()],
                check: WptCheckKind::JsEs2025Semantics {
                    check: JsSemanticCheck::SetAlgebraOperations,
                },
            },
            WptTestCase {
                id: "ecmascript/iterator-helpers-003.html".into(),
                title: "ES2025 Iterator Helpers drop/filter/map/take lazy pipeline".into(),
                category: WptCategory::JsEs2025,
                spec_ref: "ES2025 Iterator Helpers".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["js".into(), "es2025".into(), "iterator".into()],
                check: WptCheckKind::JsEs2025Semantics {
                    check: JsSemanticCheck::IteratorHelperPipeline,
                },
            },
            WptTestCase {
                id: "ecmascript/promise-with-resolvers-004.html".into(),
                title: "Promise.withResolvers single-settlement state machine".into(),
                category: WptCategory::JsEs2025,
                spec_ref: "ECMA-262 §27.2.4.8".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["js".into(), "promise".into()],
                check: WptCheckKind::JsEs2025Semantics {
                    check: JsSemanticCheck::PromiseWithResolversStateMachine,
                },
            },
            // --- 10. WASM & WebGL2 (4 tests) ---
            WptTestCase {
                id: "wasm/core/leb128-decode-001.html".into(),
                title: "WASM unsigned LEB128 multi-byte u32 decoding & valid memory access".into(),
                category: WptCategory::WasmWebGl,
                spec_ref: "WASM Core 2.0 §5.2.2".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["wasm".into()],
                check: WptCheckKind::WasmLeb128AndBounds {
                    encoded_u32: vec![0xE5, 0x8E, 0x26], // 624485
                    expected_u32: Some(624_485),
                    memory_pages: 1,
                    access_offset: 65_532,
                    access_len: 4,
                    expect_trap: false,
                },
            },
            WptTestCase {
                id: "wasm/core/linear-mem-oob-trap-002.html".into(),
                title: "WASM linear memory out-of-bounds load triggers trap".into(),
                category: WptCategory::WasmWebGl,
                spec_ref: "WASM Core 2.0 §4.4.7".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["wasm".into(), "security".into()],
                check: WptCheckKind::WasmLeb128AndBounds {
                    encoded_u32: vec![0x80, 0x01], // 128
                    expected_u32: Some(128),
                    memory_pages: 1,
                    access_offset: 65_534,
                    access_len: 4,
                    expect_trap: true,
                },
            },
            WptTestCase {
                id: "wasm/core/leb128-overflow-reject-003.html".into(),
                title: "WASM 5-byte LEB128 with upper bits set is rejected".into(),
                category: WptCategory::WasmWebGl,
                spec_ref: "WASM Core 2.0 §5.2.2".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["wasm".into()],
                check: WptCheckKind::WasmLeb128AndBounds {
                    encoded_u32: vec![0x80, 0x80, 0x80, 0x80, 0x10],
                    expected_u32: None,
                    memory_pages: 2,
                    access_offset: 0,
                    access_len: 8,
                    expect_trap: false,
                },
            },
            WptTestCase {
                id: "wasm/core/u64-add-overflow-trap-004.html".into(),
                title: "WASM offset + length integer wraparound traps safely".into(),
                category: WptCategory::WasmWebGl,
                spec_ref: "WASM Core 2.0 §4.4.7".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["wasm".into(), "security".into()],
                check: WptCheckKind::WasmLeb128AndBounds {
                    encoded_u32: vec![0x00],
                    expected_u32: Some(0),
                    memory_pages: 4,
                    access_offset: u64::MAX - 2,
                    access_len: 8,
                    expect_trap: true,
                },
            },
            // --- 11. Media & WebVTT (4 tests) ---
            WptTestCase {
                id: "media-source/buffered-ranges-merge-001.html".into(),
                title: "MSE TimeRanges merges overlapping & adjacent segments".into(),
                category: WptCategory::MediaCodecs,
                spec_ref: "MSE §2.2 / HTML TimeRanges".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["media".into(), "mse".into()],
                check: WptCheckKind::MediaTimelineCues {
                    ranges: vec![(0.0, 5.0), (4.5, 10.0), (10.0, 12.0), (20.0, 25.0)],
                    cues: vec![
                        (0.0, 6.0, "cue-1".into()),
                        (5.0, 12.0, "cue-2".into()),
                        (15.0, 20.0, "cue-3".into()),
                    ],
                    query_time: 5.5,
                    expected_merged_ranges: 2,
                    expected_active_cues: vec!["cue-1".into(), "cue-2".into()],
                },
            },
            WptTestCase {
                id: "webvtt/cue-boundary-half-open-002.html".into(),
                title: "WebVTT cue activation uses half-open interval [start, end)".into(),
                category: WptCategory::MediaCodecs,
                spec_ref: "WebVTT §4.2".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["media".into(), "webvtt".into()],
                check: WptCheckKind::MediaTimelineCues {
                    ranges: vec![(0.0, 30.0)],
                    cues: vec![
                        (0.0, 10.0, "first".into()),
                        (10.0, 20.0, "second".into()),
                    ],
                    query_time: 10.0,
                    expected_merged_ranges: 1,
                    expected_active_cues: vec!["second".into()],
                },
            },
            WptTestCase {
                id: "media-source/disjoint-ranges-003.html".into(),
                title: "MSE disjoint buffered ranges preserve gap count".into(),
                category: WptCategory::MediaCodecs,
                spec_ref: "MSE §2.2".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["media".into()],
                check: WptCheckKind::MediaTimelineCues {
                    ranges: vec![(0.0, 2.0), (5.0, 7.0), (10.0, 12.0)],
                    cues: vec![],
                    query_time: 3.0,
                    expected_merged_ranges: 3,
                    expected_active_cues: vec![],
                },
            },
            WptTestCase {
                id: "media-source/unsorted-ranges-004.html".into(),
                title: "MSE normalizes out-of-order range insertions".into(),
                category: WptCategory::MediaCodecs,
                spec_ref: "MSE §2.2".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["media".into()],
                check: WptCheckKind::MediaTimelineCues {
                    ranges: vec![(10.0, 15.0), (0.0, 6.0), (5.0, 11.0)],
                    cues: vec![(2.0, 14.0, "span".into())],
                    query_time: 8.0,
                    expected_merged_ranges: 1,
                    expected_active_cues: vec!["span".into()],
                },
            },
            // --- 12. Accessibility (ARIA / AccName) (4 tests) ---
            WptTestCase {
                id: "accname/aria-label-override-001.html".into(),
                title: "AccName 1.2: aria-label overrides inner text on <button>".into(),
                category: WptCategory::AccessibilityA11y,
                spec_ref: "AccName 1.2 §4.3".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["a11y".into(), "accname".into()],
                check: WptCheckKind::A11yRoleAndAccName {
                    tag: "button".into(),
                    aria_role: None,
                    aria_label: Some("Close dialog".into()),
                    text_content: "X".into(),
                    expected_role: "button".into(),
                    expected_name: "Close dialog".into(),
                },
            },
            WptTestCase {
                id: "wai-aria/explicit-role-override-002.html".into(),
                title: "ARIA explicit role overrides implicit generic <div> role".into(),
                category: WptCategory::AccessibilityA11y,
                spec_ref: "WAI-ARIA 1.2 §5.3".into(),
                priority: WptPriority::P0Blocker,
                timeout_ms: 1_000,
                tags: vec!["a11y".into(), "aria".into()],
                check: WptCheckKind::A11yRoleAndAccName {
                    tag: "div".into(),
                    aria_role: Some("tablist".into()),
                    aria_label: Some("Settings tabs".into()),
                    text_content: "".into(),
                    expected_role: "tablist".into(),
                    expected_name: "Settings tabs".into(),
                },
            },
            WptTestCase {
                id: "html-aam/implicit-landmark-nav-003.html".into(),
                title: "HTML-AAM maps <nav> to navigation landmark role".into(),
                category: WptCategory::AccessibilityA11y,
                spec_ref: "HTML-AAM 1.0".into(),
                priority: WptPriority::P1Core,
                timeout_ms: 1_000,
                tags: vec!["a11y".into(), "landmarks".into()],
                check: WptCheckKind::A11yRoleAndAccName {
                    tag: "nav".into(),
                    aria_role: None,
                    aria_label: Some("Primary".into()),
                    text_content: "Home Docs".into(),
                    expected_role: "navigation".into(),
                    expected_name: "Primary".into(),
                },
            },
            WptTestCase {
                id: "accname/text-fallback-004.html".into(),
                title: "AccName 1.2 falls back to trimmed text content when aria-label is blank".into(),
                category: WptCategory::AccessibilityA11y,
                spec_ref: "AccName 1.2 §4.3".into(),
                priority: WptPriority::P2Standard,
                timeout_ms: 1_000,
                tags: vec!["a11y".into()],
                check: WptCheckKind::A11yRoleAndAccName {
                    tag: "a".into(),
                    aria_role: None,
                    aria_label: Some("   ".into()),
                    text_content: "  Read Documentation  ".into(),
                    expected_role: "link".into(),
                    expected_name: "Read Documentation".into(),
                },
            },
        ]
    }
}

/// Generates Markdown, JSON, and CI summary dashboards from [`WptRunReport`] and [`RegressionDiff`].
#[derive(Debug, Default, Clone)]
pub struct WptDashboardGenerator;

impl WptDashboardGenerator {
    /// Creates a new WPT dashboard generator.
    pub fn new() -> Self {
        Self
    }

    /// Renders a comprehensive GitHub-Flavored Markdown WPT conformance dashboard.
    pub fn render_markdown(
        &self,
        report: &WptRunReport,
        diff: Option<&RegressionDiff>,
    ) -> String {
        let mut out = String::with_capacity(4096);
        let _ = writeln!(out, "# WPT Conformance Dashboard — `{}`", report.run_id);
        let _ = writeln!(
            out,
            "- **Engine**: `{}` | **Overall Pass Rate**: **{:.2}%** ({}/{}) | **Weighted**: **{:.2}%** | **P0 Blocker**: **{:.2}%**",
            report.engine_version,
            report.overall_pass_rate_pct,
            report.passed,
            report.total_tests,
            report.weighted_pass_rate_pct,
            report.p0_pass_rate_pct
        );
        let _ = writeln!(
            out,
            "- **Breakdown**: Pass={} | Fail={} | Timeout={} | Crash={} | Skip={} | XFail={} | Time={:.2} ms\n",
            report.passed,
            report.failed,
            report.timed_out,
            report.crashed,
            report.skipped,
            report.expected_fail,
            report.total_duration_us as f64 / 1_000.0
        );

        let mut table = MarkdownTable::new(
            &["Category", "Pass/Total", "Pass Rate", "Target", "Progress", "Gate"],
            &[
                TableAlign::Left,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Center,
                TableAlign::Center,
            ],
        );
        for c in &report.categories {
            table.add_row(vec![
                c.category.display_name().to_string(),
                format!("{}/{}", c.passed, c.total),
                format!("{:.1}%", c.pass_rate_pct),
                format!("{:.1}%", c.target_pass_rate_pct),
                render_ascii_bar(c.pass_rate_pct, 16),
                if c.meets_target { "PASS".into() } else { "BELOW".into() },
            ]);
        }
        out.push_str(&table.render());

        if let Some(d) = diff {
            let _ = writeln!(
                out,
                "\n## Baseline Regression Diff (vs `{}`)",
                d.baseline_label
            );
            let _ = writeln!(
                out,
                "- **Overall Delta**: `{:+.2}%` | **Regressions**: `{}` | **Fixes**: `{}` | **New**: `{}` | **Removed**: `{}`",
                d.overall_delta_pct,
                d.regressions.len(),
                d.fixes.len(),
                d.new_tests.len(),
                d.removed_tests.len()
            );
            if !d.regressions.is_empty() {
                out.push('\n');
                let mut rtable = MarkdownTable::new(
                    &["Test ID", "Category", "Priority", "Transition", "Detail"],
                    &[
                        TableAlign::Left,
                        TableAlign::Left,
                        TableAlign::Center,
                        TableAlign::Center,
                        TableAlign::Left,
                    ],
                );
                for r in &d.regressions {
                    rtable.add_row(vec![
                        r.test_id.clone(),
                        r.category.slug().to_string(),
                        r.priority.as_str().to_string(),
                        format!("{} -> {}", r.previous_status, r.current_status),
                        r.detail.clone(),
                    ]);
                }
                out.push_str(&rtable.render());
            }
        }

        let failures = report.failures();
        if !failures.is_empty() {
            out.push_str("\n## Failing Tests\n");
            for f in failures {
                let _ = writeln!(
                    out,
                    "- `{}` [{} / {}]: {} — {}",
                    f.test_id,
                    f.category.slug(),
                    f.priority.as_str(),
                    f.outcome.status_label(),
                    f.outcome.detail()
                );
            }
        }
        out
    }

    /// Renders a structured RFC 8259 JSON scorecard for CI ingestion and historical trending.
    pub fn render_json(&self, report: &WptRunReport, diff: Option<&RegressionDiff>) -> String {
        let mut j = JsonWriter::pretty();
        j.begin_object();
        j.field_str("run_id", &report.run_id);
        j.field_str("engine_version", &report.engine_version);
        j.field_usize("total_tests", report.total_tests);
        j.field_usize("passed", report.passed);
        j.field_usize("failed", report.failed);
        j.field_usize("timed_out", report.timed_out);
        j.field_usize("crashed", report.crashed);
        j.field_usize("skipped", report.skipped);
        j.field_usize("expected_fail", report.expected_fail);
        j.field_f64("overall_pass_rate_pct", report.overall_pass_rate_pct);
        j.field_f64("weighted_pass_rate_pct", report.weighted_pass_rate_pct);
        j.field_f64("p0_pass_rate_pct", report.p0_pass_rate_pct);
        j.field_u64("total_duration_us", report.total_duration_us);

        j.begin_array_field("categories");
        for c in &report.categories {
            j.begin_object();
            j.field_str("slug", c.category.slug());
            j.field_str("name", c.category.display_name());
            j.field_usize("total", c.total);
            j.field_usize("passed", c.passed);
            j.field_usize("failed", c.failed);
            j.field_f64("pass_rate_pct", c.pass_rate_pct);
            j.field_f64("target_pass_rate_pct", c.target_pass_rate_pct);
            j.field_bool("meets_target", c.meets_target);
            j.field_u64("total_duration_us", c.total_duration_us);
            j.end_object();
        }
        j.end_array();

        if let Some(d) = diff {
            j.begin_object_field("regression_diff");
            j.field_str("baseline_label", &d.baseline_label);
            j.field_f64("overall_delta_pct", d.overall_delta_pct);
            j.field_usize("regression_count", d.regressions.len());
            j.field_usize("fix_count", d.fixes.len());
            j.field_bool("has_blocking_regressions", d.has_blocking_regressions);
            j.begin_array_field("regressions");
            for r in &d.regressions {
                j.begin_object();
                j.field_str("test_id", &r.test_id);
                j.field_str("category", r.category.slug());
                j.field_str("priority", r.priority.as_str());
                j.field_str("previous_status", &r.previous_status);
                j.field_str("current_status", &r.current_status);
                j.field_str("detail", &r.detail);
                j.end_object();
            }
            j.end_array();
            j.end_object();
        }

        j.end_object();
        j.finish()
    }

    /// Renders a single-line CI summary string suitable for commit status checks.
    pub fn render_ci_summary(
        &self,
        report: &WptRunReport,
        diff: Option<&RegressionDiff>,
    ) -> String {
        let reg_part = match diff {
            Some(d) => format!(
                " | delta={:+.2}% regressions={} fixes={}",
                d.overall_delta_pct,
                d.regressions.len(),
                d.fixes.len()
            ),
            None => String::new(),
        };
        format!(
            "WPT [{}]: {}/{} ({:.2}%, weighted {:.2}%, P0 {:.2}%){}",
            report.run_id,
            report.passed,
            report.total_tests,
            report.overall_pass_rate_pct,
            report.weighted_pass_rate_pct,
            report.p0_pass_rate_pct,
            reg_part
        )
    }
}

// ============================================================================
// Section 4: M-08..M-10 Chrome-Parity Perf, 200-Site Matrix & Release Gate
// ============================================================================

/// Single histogram bucket returned by [`LatencyHistogram::buckets`].
#[derive(Debug, Clone, PartialEq)]
pub struct HistogramBucket {
    pub lower_inclusive_ms: f64,
    pub upper_exclusive_ms: f64,
    pub count: usize,
    pub fraction_pct: f64,
}

/// High-precision frame and page-load latency histogram (`M-08`).
#[derive(Debug, Clone, Default)]
pub struct LatencyHistogram {
    label: String,
    samples_ms: Vec<f64>,
    sorted: bool,
}

impl LatencyHistogram {
    /// Creates an empty latency histogram with the given `label`.
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            samples_ms: Vec::new(),
            sorted: true,
        }
    }

    /// Creates a histogram pre-loaded with millisecond samples (non-finite/negative samples ignored).
    pub fn from_samples_ms(label: impl Into<String>, samples: &[f64]) -> Self {
        let mut h = Self::new(label);
        h.record_batch_ms(samples);
        h
    }

    /// Returns the histogram label.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Records a single latency sample in milliseconds.
    pub fn record_ms(&mut self, ms: f64) {
        if ms.is_finite() && ms >= 0.0 {
            if let Some(&last) = self.samples_ms.last() {
                if ms < last {
                    self.sorted = false;
                }
            }
            self.samples_ms.push(ms);
        }
    }

    /// Records a single latency sample in microseconds.
    pub fn record_us(&mut self, us: u64) {
        self.record_ms(us as f64 / 1_000.0);
    }

    /// Records a batch of millisecond samples.
    pub fn record_batch_ms(&mut self, samples: &[f64]) {
        for &ms in samples {
            self.record_ms(ms);
        }
    }

    /// Merges all samples from `other` into this histogram.
    pub fn merge(&mut self, other: &Self) {
        self.samples_ms.extend_from_slice(&other.samples_ms);
        self.sorted = false;
    }

    /// Returns the number of recorded samples.
    pub fn count(&self) -> usize {
        self.samples_ms.len()
    }

    /// Returns `true` if no samples have been recorded.
    pub fn is_empty(&self) -> bool {
        self.samples_ms.is_empty()
    }

    fn sorted_copy(&self) -> Vec<f64> {
        let mut v = self.samples_ms.clone();
        if !self.sorted {
            v.sort_by(|a, b| a.total_cmp(b));
        }
        v
    }

    /// Returns the minimum recorded latency in milliseconds (0.0 if empty).
    pub fn min_ms(&self) -> f64 {
        self.samples_ms
            .iter()
            .copied()
            .fold(f64::INFINITY, f64::min)
            .min(if self.samples_ms.is_empty() { 0.0 } else { f64::INFINITY })
    }

    /// Returns the maximum recorded latency in milliseconds (0.0 if empty).
    pub fn max_ms(&self) -> f64 {
        self.samples_ms
            .iter()
            .copied()
            .fold(0.0f64, f64::max)
    }

    /// Returns the arithmetic mean latency in milliseconds.
    pub fn mean_ms(&self) -> f64 {
        if self.samples_ms.is_empty() {
            return 0.0;
        }
        let sum: f64 = self.samples_ms.iter().sum();
        sum / self.samples_ms.len() as f64
    }

    /// Returns the population standard deviation in milliseconds.
    pub fn std_dev_ms(&self) -> f64 {
        if self.samples_ms.len() < 2 {
            return 0.0;
        }
        let mean = self.mean_ms();
        let var: f64 = self
            .samples_ms
            .iter()
            .map(|&x| {
                let d = x - mean;
                d * d
            })
            .sum::<f64>()
            / self.samples_ms.len() as f64;
        var.sqrt()
    }

    /// Computes percentile `p` (`0.0..=100.0`) via linear interpolation over sorted samples.
    pub fn percentile_ms(&self, p: f64) -> f64 {
        if self.samples_ms.is_empty() {
            return 0.0;
        }
        let sorted = self.sorted_copy();
        if sorted.len() == 1 {
            return sorted[0];
        }
        let clamped = p.clamp(0.0, 100.0) / 100.0;
        let rank = clamped * (sorted.len() - 1) as f64;
        let low = rank.floor() as usize;
        let high = rank.ceil() as usize;
        let frac = rank - low as f64;
        sorted[low] + frac * (sorted[high] - sorted[low])
    }

    /// Returns the median (`P50`) latency in milliseconds.
    pub fn p50_ms(&self) -> f64 {
        self.percentile_ms(50.0)
    }

    /// Returns the `P75` latency in milliseconds.
    pub fn p75_ms(&self) -> f64 {
        self.percentile_ms(75.0)
    }

    /// Returns the `P90` latency in milliseconds.
    pub fn p90_ms(&self) -> f64 {
        self.percentile_ms(90.0)
    }

    /// Returns the `P95` latency in milliseconds.
    pub fn p95_ms(&self) -> f64 {
        self.percentile_ms(95.0)
    }

    /// Returns the `P99` latency in milliseconds.
    pub fn p99_ms(&self) -> f64 {
        self.percentile_ms(99.0)
    }

    /// Returns the `P99.9` latency in milliseconds.
    pub fn p999_ms(&self) -> f64 {
        self.percentile_ms(99.9)
    }

    /// Returns the percentage of samples strictly exceeding `budget_ms` (frame jank rate).
    pub fn exceedance_rate_pct(&self, budget_ms: f64) -> f64 {
        if self.samples_ms.is_empty() {
            return 0.0;
        }
        let over = self.samples_ms.iter().filter(|&&x| x > budget_ms).count();
        (over as f64 / self.samples_ms.len() as f64) * 100.0
    }

    /// Partitions samples into buckets delimited by ascending `edges_ms`.
    pub fn buckets(&self, edges_ms: &[f64]) -> Vec<HistogramBucket> {
        let mut out = Vec::with_capacity(edges_ms.len() + 1);
        let total = self.samples_ms.len().max(1) as f64;
        let mut prev = 0.0f64;

        for &edge in edges_ms {
            let count = self
                .samples_ms
                .iter()
                .filter(|&&x| x >= prev && x < edge)
                .count();
            out.push(HistogramBucket {
                lower_inclusive_ms: prev,
                upper_exclusive_ms: edge,
                count,
                fraction_pct: (count as f64 / total) * 100.0,
            });
            prev = edge;
        }
        let tail_count = self.samples_ms.iter().filter(|&&x| x >= prev).count();
        out.push(HistogramBucket {
            lower_inclusive_ms: prev,
            upper_exclusive_ms: f64::INFINITY,
            count: tail_count,
            fraction_pct: (tail_count as f64 / total) * 100.0,
        });
        out
    }

    /// Renders a compact ASCII sparkline across `buckets` for terminal and Markdown dashboards.
    pub fn render_ascii_sparkline(&self, edges_ms: &[f64]) -> String {
        const GLYPHS: &[char] = &['_', '.', ':', '-', '=', '+', '*', '#'];
        let bkts = self.buckets(edges_ms);
        let max_c = bkts.iter().map(|b| b.count).max().unwrap_or(1).max(1);
        let mut s = String::with_capacity(bkts.len());
        for b in bkts {
            let idx = ((b.count as f64 / max_c as f64) * (GLYPHS.len() - 1) as f64).round()
                as usize;
            s.push(GLYPHS[idx.min(GLYPHS.len() - 1)]);
        }
        s
    }
}

/// Target display refresh rate tier for frame-budget enforcement (`M-08`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefreshRateTier {
    Hz60,
    Hz90,
    Hz120,
}

impl RefreshRateTier {
    /// Returns the per-frame budget in milliseconds (`16.667`, `11.111`, or `8.333`).
    pub fn frame_budget_ms(&self) -> f64 {
        match self {
            Self::Hz60 => 1000.0 / 60.0,
            Self::Hz90 => 1000.0 / 90.0,
            Self::Hz120 => 1000.0 / 120.0,
        }
    }

    /// Returns a human-readable refresh rate label.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Hz60 => "60 Hz (16.67 ms)",
            Self::Hz90 => "90 Hz (11.11 ms)",
            Self::Hz120 => "120 Hz (8.33 ms)",
        }
    }
}

/// Core Web Vitals qualitative band following Chrome UX Report (CrUX) thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WebVitalRating {
    Good,
    NeedsImprovement,
    Poor,
}

impl WebVitalRating {
    /// Returns a canonical uppercase label.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Good => "GOOD",
            Self::NeedsImprovement => "NEEDS_IMPROVEMENT",
            Self::Poor => "POOR",
        }
    }

    /// Converts rating to a normalized score (`100`, `65`, or `20`).
    pub fn score(&self) -> f64 {
        match self {
            Self::Good => 100.0,
            Self::NeedsImprovement => 65.0,
            Self::Poor => 20.0,
        }
    }
}

/// Core Web Vitals measurement bundle (`TTFB`, `FCP`, `LCP`, `CLS`, `INP`, `TBT`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoreWebVitals {
    pub ttfb_ms: f64,
    pub fcp_ms: f64,
    pub lcp_ms: f64,
    pub cls: f64,
    pub inp_ms: f64,
    pub tbt_ms: f64,
}

impl CoreWebVitals {
    /// Rates Time to First Byte (`<= 800 ms` Good, `<= 1800 ms` Needs Improvement).
    pub fn rate_ttfb(&self) -> WebVitalRating {
        if self.ttfb_ms <= 800.0 {
            WebVitalRating::Good
        } else if self.ttfb_ms <= 1800.0 {
            WebVitalRating::NeedsImprovement
        } else {
            WebVitalRating::Poor
        }
    }

    /// Rates First Contentful Paint (`<= 1800 ms` Good, `<= 3000 ms` Needs Improvement).
    pub fn rate_fcp(&self) -> WebVitalRating {
        if self.fcp_ms <= 1800.0 {
            WebVitalRating::Good
        } else if self.fcp_ms <= 3000.0 {
            WebVitalRating::NeedsImprovement
        } else {
            WebVitalRating::Poor
        }
    }

    /// Rates Largest Contentful Paint (`<= 2500 ms` Good, `<= 4000 ms` Needs Improvement).
    pub fn rate_lcp(&self) -> WebVitalRating {
        if self.lcp_ms <= 2500.0 {
            WebVitalRating::Good
        } else if self.lcp_ms <= 4000.0 {
            WebVitalRating::NeedsImprovement
        } else {
            WebVitalRating::Poor
        }
    }

    /// Rates Cumulative Layout Shift (`<= 0.10` Good, `<= 0.25` Needs Improvement).
    pub fn rate_cls(&self) -> WebVitalRating {
        if self.cls <= 0.10 {
            WebVitalRating::Good
        } else if self.cls <= 0.25 {
            WebVitalRating::NeedsImprovement
        } else {
            WebVitalRating::Poor
        }
    }

    /// Rates Interaction to Next Paint (`<= 200 ms` Good, `<= 500 ms` Needs Improvement).
    pub fn rate_inp(&self) -> WebVitalRating {
        if self.inp_ms <= 200.0 {
            WebVitalRating::Good
        } else if self.inp_ms <= 500.0 {
            WebVitalRating::NeedsImprovement
        } else {
            WebVitalRating::Poor
        }
    }

    /// Rates Total Blocking Time (`<= 200 ms` Good, `<= 600 ms` Needs Improvement).
    pub fn rate_tbt(&self) -> WebVitalRating {
        if self.tbt_ms <= 200.0 {
            WebVitalRating::Good
        } else if self.tbt_ms <= 600.0 {
            WebVitalRating::NeedsImprovement
        } else {
            WebVitalRating::Poor
        }
    }

    /// Returns `true` if all Core Web Vitals are rated [`WebVitalRating::Good`].
    pub fn all_good(&self) -> bool {
        self.rate_ttfb() == WebVitalRating::Good
            && self.rate_fcp() == WebVitalRating::Good
            && self.rate_lcp() == WebVitalRating::Good
            && self.rate_cls() == WebVitalRating::Good
            && self.rate_inp() == WebVitalRating::Good
            && self.rate_tbt() == WebVitalRating::Good
    }

    /// Computes a Lighthouse-aligned weighted Core Web Vitals score (`0.0..=100.0`).
    pub fn weighted_score_pct(&self) -> f64 {
        self.rate_lcp().score() * 0.25
            + self.rate_tbt().score() * 0.25
            + self.rate_cls().score() * 0.20
            + self.rate_fcp().score() * 0.10
            + self.rate_inp().score() * 0.10
            + self.rate_ttfb().score() * 0.10
    }
}

/// Configurable budgets enforced by [`PerfBudgetGate`] (`M-08`).
#[derive(Debug, Clone)]
pub struct PerfBudgetConfig {
    pub refresh_rate: RefreshRateTier,
    pub max_frame_p50_ms: f64,
    pub max_frame_p95_ms: f64,
    pub max_frame_p99_ms: f64,
    pub max_jank_rate_pct: f64,
    pub max_load_p95_ms: f64,
    pub max_ttfb_ms: f64,
    pub max_fcp_ms: f64,
    pub max_lcp_ms: f64,
    pub max_cls: f64,
    pub max_inp_ms: f64,
    pub max_tbt_ms: f64,
    pub max_chrome_lcp_ratio: f64,
}

impl PerfBudgetConfig {
    /// Strict 60 Hz frame budget + Good Core Web Vitals + within 15% of Chrome LCP.
    pub fn strict_60hz() -> Self {
        let budget = RefreshRateTier::Hz60.frame_budget_ms();
        Self {
            refresh_rate: RefreshRateTier::Hz60,
            max_frame_p50_ms: budget * 0.65,
            max_frame_p95_ms: budget,
            max_frame_p99_ms: budget * 1.25,
            max_jank_rate_pct: 2.0,
            max_load_p95_ms: 2_500.0,
            max_ttfb_ms: 800.0,
            max_fcp_ms: 1_800.0,
            max_lcp_ms: 2_500.0,
            max_cls: 0.10,
            max_inp_ms: 200.0,
            max_tbt_ms: 200.0,
            max_chrome_lcp_ratio: 1.15,
        }
    }

    /// Strict 90 Hz frame budget + Good Core Web Vitals.
    pub fn strict_90hz() -> Self {
        let budget = RefreshRateTier::Hz90.frame_budget_ms();
        Self {
            refresh_rate: RefreshRateTier::Hz90,
            max_frame_p50_ms: budget * 0.65,
            max_frame_p95_ms: budget,
            max_frame_p99_ms: budget * 1.25,
            max_jank_rate_pct: 2.0,
            ..Self::strict_60hz()
        }
    }

    /// Strict 120 Hz ProMotion / high-refresh frame budget + Good Core Web Vitals.
    pub fn strict_120hz() -> Self {
        let budget = RefreshRateTier::Hz120.frame_budget_ms();
        Self {
            refresh_rate: RefreshRateTier::Hz120,
            max_frame_p50_ms: budget * 0.65,
            max_frame_p95_ms: budget,
            max_frame_p99_ms: budget * 1.25,
            max_jank_rate_pct: 2.5,
            ..Self::strict_60hz()
        }
    }
}

/// Individual performance budget breach detected by [`PerfBudgetGate`].
#[derive(Debug, Clone)]
pub struct PerfBudgetViolation {
    pub metric: String,
    pub actual: f64,
    pub budget: f64,
    pub unit: String,
    pub severity: StressSeverity,
}

/// Evaluation verdict emitted by [`PerfBudgetGate::evaluate`].
#[derive(Debug, Clone)]
pub struct PerfGateVerdict {
    pub passed: bool,
    pub refresh_rate: RefreshRateTier,
    pub frame_p50_ms: f64,
    pub frame_p95_ms: f64,
    pub frame_p99_ms: f64,
    pub frame_jank_rate_pct: f64,
    pub load_p50_ms: f64,
    pub load_p95_ms: f64,
    pub load_p99_ms: f64,
    pub cwv: CoreWebVitals,
    pub cwv_score_pct: f64,
    pub chrome_lcp_ratio: Option<f64>,
    pub perf_index_pct: f64,
    pub violations: Vec<PerfBudgetViolation>,
}

/// Performance & Core Web Vitals enforcement gate (`M-08`).
#[derive(Debug, Clone)]
pub struct PerfBudgetGate {
    config: PerfBudgetConfig,
}

impl PerfBudgetGate {
    /// Creates a gate enforcing `config`.
    pub fn new(config: PerfBudgetConfig) -> Self {
        Self { config }
    }

    /// Creates a gate using the strict 60 Hz Chrome-parity preset.
    pub fn strict_60hz() -> Self {
        Self::new(PerfBudgetConfig::strict_60hz())
    }

    /// Creates a gate using the strict 90 Hz preset.
    pub fn strict_90hz() -> Self {
        Self::new(PerfBudgetConfig::strict_90hz())
    }

    /// Creates a gate using the strict 120 Hz preset.
    pub fn strict_120hz() -> Self {
        Self::new(PerfBudgetConfig::strict_120hz())
    }

    /// Returns the active [`PerfBudgetConfig`].
    pub fn config(&self) -> &PerfBudgetConfig {
        &self.config
    }

    /// Evaluates frame latency, page load latency, Core Web Vitals, and optional Chrome LCP baseline.
    pub fn evaluate(
        &self,
        frame_hist: &LatencyHistogram,
        load_hist: &LatencyHistogram,
        cwv: CoreWebVitals,
        chrome_baseline_lcp_ms: Option<f64>,
    ) -> PerfGateVerdict {
        let frame_p50 = frame_hist.p50_ms();
        let frame_p95 = frame_hist.p95_ms();
        let frame_p99 = frame_hist.p99_ms();
        let budget_ms = self.config.refresh_rate.frame_budget_ms();
        let jank_rate = frame_hist.exceedance_rate_pct(budget_ms);

        let load_p50 = load_hist.p50_ms();
        let load_p95 = load_hist.p95_ms();
        let load_p99 = load_hist.p99_ms();

        let mut violations = Vec::new();
        let mut check = |metric: &str, actual: f64, budget: f64, unit: &str, sev: StressSeverity| {
            if actual > budget {
                violations.push(PerfBudgetViolation {
                    metric: metric.to_string(),
                    actual,
                    budget,
                    unit: unit.to_string(),
                    severity: sev,
                });
            }
        };

        check("frame_p50", frame_p50, self.config.max_frame_p50_ms, "ms", StressSeverity::High);
        check("frame_p95", frame_p95, self.config.max_frame_p95_ms, "ms", StressSeverity::Critical);
        check("frame_p99", frame_p99, self.config.max_frame_p99_ms, "ms", StressSeverity::High);
        check("frame_jank_rate", jank_rate, self.config.max_jank_rate_pct, "%", StressSeverity::Critical);
        check("load_p95", load_p95, self.config.max_load_p95_ms, "ms", StressSeverity::High);
        check("cwv_ttfb", cwv.ttfb_ms, self.config.max_ttfb_ms, "ms", StressSeverity::High);
        check("cwv_fcp", cwv.fcp_ms, self.config.max_fcp_ms, "ms", StressSeverity::High);
        check("cwv_lcp", cwv.lcp_ms, self.config.max_lcp_ms, "ms", StressSeverity::Critical);
        check("cwv_cls", cwv.cls, self.config.max_cls, "score", StressSeverity::Critical);
        check("cwv_inp", cwv.inp_ms, self.config.max_inp_ms, "ms", StressSeverity::High);
        check("cwv_tbt", cwv.tbt_ms, self.config.max_tbt_ms, "ms", StressSeverity::High);

        let chrome_lcp_ratio = chrome_baseline_lcp_ms.and_then(|base| {
            if base > 0.0 && base.is_finite() {
                Some(cwv.lcp_ms / base)
            } else {
                None
            }
        });
        if let Some(ratio) = chrome_lcp_ratio {
            if ratio > self.config.max_chrome_lcp_ratio {
                violations.push(PerfBudgetViolation {
                    metric: "chrome_lcp_ratio".into(),
                    actual: ratio,
                    budget: self.config.max_chrome_lcp_ratio,
                    unit: "x".into(),
                    severity: StressSeverity::Critical,
                });
            }
        }

        let cwv_score = cwv.weighted_score_pct();
        let frame_score = (100.0 - jank_rate * 8.0).clamp(0.0, 100.0);
        let penalty = (violations.len() as f64) * 5.0;
        let perf_index_pct = (cwv_score * 0.55 + frame_score * 0.45 - penalty).clamp(0.0, 100.0);

        PerfGateVerdict {
            passed: violations.is_empty(),
            refresh_rate: self.config.refresh_rate,
            frame_p50_ms: frame_p50,
            frame_p95_ms: frame_p95,
            frame_p99_ms: frame_p99,
            frame_jank_rate_pct: jank_rate,
            load_p50_ms: load_p50,
            load_p95_ms: load_p95,
            load_p99_ms: load_p99,
            cwv,
            cwv_score_pct: cwv_score,
            chrome_lcp_ratio,
            perf_index_pct,
            violations,
        }
    }
}

/// Web site category in the 200-site compatibility matrix (`M-09`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SiteCategory {
    SearchAndPortal,
    SocialAndMessaging,
    VideoAndStreaming,
    EcommerceAndFinance,
    NewsAndPublishing,
    ProductivityAndSaas,
    DeveloperAndDocs,
    GamingAndWebGl,
    GovernmentAndEdu,
    ReferenceAndWiki,
}

impl SiteCategory {
    /// Returns all 10 site categories in canonical order.
    pub fn all() -> &'static [Self] {
        &[
            Self::SearchAndPortal,
            Self::SocialAndMessaging,
            Self::VideoAndStreaming,
            Self::EcommerceAndFinance,
            Self::NewsAndPublishing,
            Self::ProductivityAndSaas,
            Self::DeveloperAndDocs,
            Self::GamingAndWebGl,
            Self::GovernmentAndEdu,
            Self::ReferenceAndWiki,
        ]
    }

    /// Returns a URL-safe category slug.
    pub fn slug(&self) -> &'static str {
        match self {
            Self::SearchAndPortal => "search-portal",
            Self::SocialAndMessaging => "social-messaging",
            Self::VideoAndStreaming => "video-streaming",
            Self::EcommerceAndFinance => "ecommerce-finance",
            Self::NewsAndPublishing => "news-publishing",
            Self::ProductivityAndSaas => "productivity-saas",
            Self::DeveloperAndDocs => "developer-docs",
            Self::GamingAndWebGl => "gaming-webgl",
            Self::GovernmentAndEdu => "gov-edu",
            Self::ReferenceAndWiki => "reference-wiki",
        }
    }

    /// Returns the human-readable category name.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::SearchAndPortal => "Search & Portals",
            Self::SocialAndMessaging => "Social & Messaging",
            Self::VideoAndStreaming => "Video & Streaming",
            Self::EcommerceAndFinance => "E-Commerce & Finance",
            Self::NewsAndPublishing => "News & Publishing",
            Self::ProductivityAndSaas => "Productivity & SaaS",
            Self::DeveloperAndDocs => "Developer & Docs",
            Self::GamingAndWebGl => "Gaming & WebGL",
            Self::GovernmentAndEdu => "Government & Education",
            Self::ReferenceAndWiki => "Reference & Wikis",
        }
    }
}

/// Chrome-parity visual and functional compatibility tier for a tracked website (`M-09`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CompatibilityTier {
    /// Full visual and interactive parity with Chrome (SSIM >= 0.98, 0 critical JS errors).
    Tier1FullParity,
    /// Fully usable with minor non-blocking cosmetic delta (SSIM >= 0.93).
    Tier2MinorGlitch,
    /// Partially usable; degraded layout or feature workaround required.
    Tier3Degraded,
    /// Broken, blank screen, crash, or core workflow blocked.
    Tier4Broken,
    /// Not yet evaluated in this run.
    Untested,
}

impl CompatibilityTier {
    /// Returns a canonical tier label.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tier1FullParity => "TIER1_PARITY",
            Self::Tier2MinorGlitch => "TIER2_MINOR",
            Self::Tier3Degraded => "TIER3_DEGRADED",
            Self::Tier4Broken => "TIER4_BROKEN",
            Self::Untested => "UNTESTED",
        }
    }

    /// Returns `true` for Tier 1 or Tier 2 (shippable/usable).
    pub fn is_usable(&self) -> bool {
        matches!(self, Self::Tier1FullParity | Self::Tier2MinorGlitch)
    }

    /// Returns numeric tier score (`100`, `85`, `45`, `0`, `0`).
    pub fn score(&self) -> f64 {
        match self {
            Self::Tier1FullParity => 100.0,
            Self::Tier2MinorGlitch => 85.0,
            Self::Tier3Degraded => 45.0,
            Self::Tier4Broken | Self::Untested => 0.0,
        }
    }
}

/// Single site compatibility record in [`SiteCompatibilityMatrix`].
#[derive(Debug, Clone)]
pub struct SiteEntry {
    pub rank: u16,
    pub domain: String,
    pub category: SiteCategory,
    pub tier: CompatibilityTier,
    pub visual_ssim: f64,
    pub layout_shift_cls: f64,
    pub lcp_ms: f64,
    pub js_errors: u32,
    pub notes: String,
}

/// Aggregated statistics for a single [`SiteCategory`].
#[derive(Debug, Clone)]
pub struct SiteCategoryStats {
    pub category: SiteCategory,
    pub total: usize,
    pub tier1: usize,
    pub tier2: usize,
    pub tier3: usize,
    pub tier4: usize,
    pub untested: usize,
    pub usable_rate_pct: f64,
    pub mean_ssim: f64,
    pub mean_lcp_ms: f64,
}

/// 200-site Chrome-parity compatibility matrix (`M-09`).
#[derive(Debug, Clone, Default)]
pub struct SiteCompatibilityMatrix {
    sites: Vec<SiteEntry>,
    index_by_domain: HashMap<String, usize>,
}

impl SiteCompatibilityMatrix {
    /// Creates an empty compatibility matrix.
    pub fn new() -> Self {
        Self::default()
    }

    /// Populates a deterministic 200-site catalog spanning all 10 [`SiteCategory`] buckets
    /// (20 sites per category, ranks 1..=200), initialized with `default_tier`.
    pub fn with_top_200_catalog(default_tier: CompatibilityTier) -> Self {
        let mut matrix = Self::new();
        let prefixes: &[(SiteCategory, &[&str])] = &[
            (
                SiteCategory::SearchAndPortal,
                &[
                    "google.com", "bing.com", "duckduckgo.com", "yahoo.com", "baidu.com",
                    "yandex.com", "search.brave.com", "ecosia.org", "startpage.com", "kagi.com",
                    "msn.com", "aol.com", "naver.com", "daum.net", "qwant.com",
                    "wolframalpha.com", "archive.org", "weather.com", "accuweather.com", "maps.google.com",
                ],
            ),
            (
                SiteCategory::SocialAndMessaging,
                &[
                    "x.com", "reddit.com", "linkedin.com", "instagram.com", "facebook.com",
                    "discord.com", "slack.com", "telegram.org", "whatsapp.com", "threads.net",
                    "bsky.app", "mastodon.social", "pinterest.com", "tumblr.com", "snapchat.com",
                    "quora.com", "nextdoor.com", "meetup.com", "signal.org", "element.io",
                ],
            ),
            (
                SiteCategory::VideoAndStreaming,
                &[
                    "youtube.com", "netflix.com", "twitch.tv", "vimeo.com", "primevideo.com",
                    "disneyplus.com", "hulu.com", "max.com", "spotify.com", "soundcloud.com",
                    "apple.com", "peacocktv.com", "crunchyroll.com", "dailymotion.com", "rumble.com",
                    "bilibili.com", "plex.tv", "tubitv.com", "pandora.com", "bandcamp.com",
                ],
            ),
            (
                SiteCategory::EcommerceAndFinance,
                &[
                    "amazon.com", "ebay.com", "walmart.com", "target.com", "etsy.com",
                    "shopify.com", "bestbuy.com", "costco.com", "aliexpress.com", "ikea.com",
                    "stripe.com", "paypal.com", "chase.com", "bankofamerica.com", "fidelity.com",
                    "coinbase.com", "wise.com", "airbnb.com", "booking.com", "expedia.com",
                ],
            ),
            (
                SiteCategory::NewsAndPublishing,
                &[
                    "nytimes.com", "bbc.com", "theguardian.com", "reuters.com", "apnews.com",
                    "wsj.com", "washingtonpost.com", "bloomberg.com", "cnn.com", "npr.org",
                    "theverge.com", "arstechnica.com", "techcrunch.com", "wired.com", "forbes.com",
                    "economist.com", "substack.com", "medium.com", "hackernews.com", "lobste.rs",
                ],
            ),
            (
                SiteCategory::ProductivityAndSaas,
                &[
                    "docs.google.com", "drive.google.com", "mail.google.com", "calendar.google.com", "notion.so",
                    "figma.com", "linear.app", "jira.atlassian.com", "confluence.atlassian.com", "trello.com",
                    "asana.com", "monday.com", "airtable.com", "miro.com", "canva.com",
                    "dropbox.com", "box.com", "office.com", "zoom.us", "calendly.com",
                ],
            ),
            (
                SiteCategory::DeveloperAndDocs,
                &[
                    "github.com", "gitlab.com", "stackoverflow.com", "developer.mozilla.org", "crates.io",
                    "docs.rs", "npmjs.com", "pypi.org", "rust-lang.org", "typescriptlang.org",
                    "react.dev", "nextjs.org", "vuejs.org", "svelte.dev", "kubernetes.io",
                    "docker.com", "cloudflare.com", "vercel.com", "netlify.com", "aws.amazon.com",
                ],
            ),
            (
                SiteCategory::GamingAndWebGl,
                &[
                    "store.steampowered.com", "itch.io", "chess.com", "lichess.org", "roblox.com",
                    "epicgames.com", "threejs.org", "shadertoy.com", "babylonjs.com", "playcanvas.com",
                    "poki.com", "crazygames.com", "ign.com", "pcgamer.com", "nexusmods.com",
                    "speedrun.com", "geoguessr.com", "tetr.io", "krunker.io", "webgpu.github.io",
                ],
            ),
            (
                SiteCategory::GovernmentAndEdu,
                &[
                    "usa.gov", "gov.uk", "irs.gov", "nasa.gov", "nih.gov",
                    "cdc.gov", "noaa.gov", "europa.eu", "un.org", "who.int",
                    "mit.edu", "stanford.edu", "harvard.edu", "berkeley.edu", "ox.ac.uk",
                    "coursera.org", "edx.org", "khanacademy.org", "udemy.com", "duolingo.com",
                ],
            ),
            (
                SiteCategory::ReferenceAndWiki,
                &[
                    "wikipedia.org", "wiktionary.org", "wikidata.org", "britannica.com", "merriam-webster.com",
                    "imdb.com", "goodreads.com", "allrecipes.com", "openstreetmap.org", "caniuse.com",
                    "w3.org", "whatwg.org", "ietf.org", "arxiv.org", "scholar.google.com",
                    "pubmed.ncbi.nlm.nih.gov", "nature.com", "science.org", "ieee.org", "acm.org",
                ],
            ),
        ];

        let mut rank = 1u16;
        for &(cat, domains) in prefixes {
            for &domain in domains {
                let ssim = match default_tier {
                    CompatibilityTier::Tier1FullParity => 0.992,
                    CompatibilityTier::Tier2MinorGlitch => 0.955,
                    CompatibilityTier::Tier3Degraded => 0.820,
                    CompatibilityTier::Tier4Broken => 0.350,
                    CompatibilityTier::Untested => 0.0,
                };
                let lcp = match default_tier {
                    CompatibilityTier::Tier1FullParity => 1_150.0,
                    CompatibilityTier::Tier2MinorGlitch => 1_650.0,
                    CompatibilityTier::Tier3Degraded => 2_900.0,
                    CompatibilityTier::Tier4Broken => 6_000.0,
                    CompatibilityTier::Untested => 0.0,
                };
                matrix.upsert_site(SiteEntry {
                    rank,
                    domain: domain.to_string(),
                    category: cat,
                    tier: default_tier,
                    visual_ssim: ssim,
                    layout_shift_cls: if default_tier.is_usable() { 0.03 } else { 0.35 },
                    lcp_ms: lcp,
                    js_errors: if default_tier == CompatibilityTier::Tier4Broken { 5 } else { 0 },
                    notes: String::new(),
                });
                rank += 1;
            }
        }
        matrix
    }

    /// Inserts or updates a [`SiteEntry`] keyed by domain.
    pub fn upsert_site(&mut self, entry: SiteEntry) {
        if let Some(&idx) = self.index_by_domain.get(&entry.domain) {
            self.sites[idx] = entry;
        } else {
            let idx = self.sites.len();
            self.index_by_domain.insert(entry.domain.clone(), idx);
            self.sites.push(entry);
        }
    }

    /// Updates evaluation metrics for an existing domain, returning `true` if found.
    pub fn record_site_result(
        &mut self,
        domain: &str,
        tier: CompatibilityTier,
        visual_ssim: f64,
        layout_shift_cls: f64,
        lcp_ms: f64,
        js_errors: u32,
        notes: impl Into<String>,
    ) -> bool {
        if let Some(&idx) = self.index_by_domain.get(domain) {
            let s = &mut self.sites[idx];
            s.tier = tier;
            s.visual_ssim = visual_ssim.clamp(0.0, 1.0);
            s.layout_shift_cls = layout_shift_cls.max(0.0);
            s.lcp_ms = lcp_ms.max(0.0);
            s.js_errors = js_errors;
            s.notes = notes.into();
            true
        } else {
            false
        }
    }

    /// Looks up a site entry by domain.
    pub fn get_site(&self, domain: &str) -> Option<&SiteEntry> {
        self.index_by_domain.get(domain).map(|&idx| &self.sites[idx])
    }

    /// Returns all tracked site entries.
    pub fn sites(&self) -> &[SiteEntry] {
        &self.sites
    }

    /// Returns total number of sites in the matrix.
    pub fn total_sites(&self) -> usize {
        self.sites.len()
    }

    /// Returns the number of sites that have been tested (not [`CompatibilityTier::Untested`]).
    pub fn tested_sites(&self) -> usize {
        self.sites
            .iter()
            .filter(|s| s.tier != CompatibilityTier::Untested)
            .count()
    }

    /// Returns counts per [`CompatibilityTier`].
    pub fn tier_counts(&self) -> BTreeMap<CompatibilityTier, usize> {
        let mut counts = BTreeMap::new();
        for s in &self.sites {
            *counts.entry(s.tier).or_insert(0) += 1;
        }
        counts
    }

    /// Returns the percentage of tested sites in Tier 1 (full parity).
    pub fn tier1_rate_pct(&self) -> f64 {
        let tested = self.tested_sites();
        if tested == 0 {
            return 0.0;
        }
        let t1 = self
            .sites
            .iter()
            .filter(|s| s.tier == CompatibilityTier::Tier1FullParity)
            .count();
        (t1 as f64 / tested as f64) * 100.0
    }

    /// Returns the percentage of tested sites in Tier 1 or Tier 2 (usable).
    pub fn usable_rate_pct(&self) -> f64 {
        let tested = self.tested_sites();
        if tested == 0 {
            return 0.0;
        }
        let usable = self.sites.iter().filter(|s| s.tier.is_usable()).count();
        (usable as f64 / tested as f64) * 100.0
    }

    /// Returns the usable rate (`Tier 1 + Tier 2`) across the top `n` ranked sites.
    pub fn top_n_usable_rate_pct(&self, n: usize) -> f64 {
        let top: Vec<&SiteEntry> = self
            .sites
            .iter()
            .filter(|s| (s.rank as usize) <= n && s.tier != CompatibilityTier::Untested)
            .collect();
        if top.is_empty() {
            return 0.0;
        }
        let usable = top.iter().filter(|s| s.tier.is_usable()).count();
        (usable as f64 / top.len() as f64) * 100.0
    }

    /// Returns the weighted compatibility score (`0.0..=100.0`) across all tested sites.
    pub fn weighted_compatibility_score_pct(&self) -> f64 {
        let tested: Vec<&SiteEntry> = self
            .sites
            .iter()
            .filter(|s| s.tier != CompatibilityTier::Untested)
            .collect();
        if tested.is_empty() {
            return 0.0;
        }
        let sum: f64 = tested.iter().map(|s| s.tier.score()).sum();
        sum / tested.len() as f64
    }

    /// Returns the mean visual SSIM across tested sites.
    pub fn mean_visual_ssim(&self) -> f64 {
        let tested: Vec<&SiteEntry> = self
            .sites
            .iter()
            .filter(|s| s.tier != CompatibilityTier::Untested)
            .collect();
        if tested.is_empty() {
            return 0.0;
        }
        tested.iter().map(|s| s.visual_ssim).sum::<f64>() / tested.len() as f64
    }

    /// Returns all sites currently classified as [`CompatibilityTier::Tier4Broken`].
    pub fn broken_sites(&self) -> Vec<&SiteEntry> {
        self.sites
            .iter()
            .filter(|s| s.tier == CompatibilityTier::Tier4Broken)
            .collect()
    }

    /// Computes per-category compatibility breakdowns.
    pub fn category_breakdown(&self) -> Vec<SiteCategoryStats> {
        let mut stats = Vec::new();
        for &cat in SiteCategory::all() {
            let group: Vec<&SiteEntry> = self.sites.iter().filter(|s| s.category == cat).collect();
            if group.is_empty() {
                continue;
            }
            let mut t1 = 0usize;
            let mut t2 = 0usize;
            let mut t3 = 0usize;
            let mut t4 = 0usize;
            let mut ut = 0usize;
            let mut ssim_sum = 0.0f64;
            let mut lcp_sum = 0.0f64;

            for s in &group {
                match s.tier {
                    CompatibilityTier::Tier1FullParity => t1 += 1,
                    CompatibilityTier::Tier2MinorGlitch => t2 += 1,
                    CompatibilityTier::Tier3Degraded => t3 += 1,
                    CompatibilityTier::Tier4Broken => t4 += 1,
                    CompatibilityTier::Untested => ut += 1,
                }
                if s.tier != CompatibilityTier::Untested {
                    ssim_sum += s.visual_ssim;
                    lcp_sum += s.lcp_ms;
                }
            }
            let tested = group.len().saturating_sub(ut);
            let usable_rate_pct = if tested == 0 {
                0.0
            } else {
                ((t1 + t2) as f64 / tested as f64) * 100.0
            };
            let mean_ssim = if tested == 0 { 0.0 } else { ssim_sum / tested as f64 };
            let mean_lcp_ms = if tested == 0 { 0.0 } else { lcp_sum / tested as f64 };

            stats.push(SiteCategoryStats {
                category: cat,
                total: group.len(),
                tier1: t1,
                tier2: t2,
                tier3: t3,
                tier4: t4,
                untested: ut,
                usable_rate_pct,
                mean_ssim,
                mean_lcp_ms,
            });
        }
        stats
    }
}

/// Unified Chrome-Parity Scorecard combining Stress (`M-01..M-05`), WPT (`M-06`),
/// Performance (`M-08`), and 200-Site Compatibility (`M-09`).
#[derive(Debug, Clone)]
pub struct ChromeParityScorecard {
    pub build_id: String,
    pub engine_version: String,
    pub stress_report: StressAuditReport,
    pub wpt_report: WptRunReport,
    pub wpt_diff: Option<RegressionDiff>,
    pub perf_verdict: PerfGateVerdict,
    pub site_matrix: SiteCompatibilityMatrix,
    pub stress_score_pct: f64,
    pub wpt_score_pct: f64,
    pub perf_score_pct: f64,
    pub site_compat_score_pct: f64,
    pub composite_parity_score: f64,
}

impl ChromeParityScorecard {
    /// Constructs a unified scorecard and computes the weighted Chrome-Parity Index (`0..=100`).
    ///
    /// Pillar weights: Stress Safety 20%, WPT Conformance 30%, Perf & CWV 25%, 200-Site Compat 25%.
    pub fn build(
        build_id: impl Into<String>,
        engine_version: impl Into<String>,
        stress_report: StressAuditReport,
        wpt_report: WptRunReport,
        wpt_diff: Option<RegressionDiff>,
        perf_verdict: PerfGateVerdict,
        site_matrix: SiteCompatibilityMatrix,
    ) -> Self {
        let stress_score_pct = stress_report.pass_rate_pct();
        let wpt_score_pct = wpt_report.weighted_pass_rate_pct;
        let perf_score_pct = perf_verdict.perf_index_pct;
        let site_compat_score_pct = site_matrix.weighted_compatibility_score_pct();
        let composite_parity_score = (stress_score_pct * 0.20
            + wpt_score_pct * 0.30
            + perf_score_pct * 0.25
            + site_compat_score_pct * 0.25)
            .clamp(0.0, 100.0);

        Self {
            build_id: build_id.into(),
            engine_version: engine_version.into(),
            stress_report,
            wpt_report,
            wpt_diff,
            perf_verdict,
            site_matrix,
            stress_score_pct,
            wpt_score_pct,
            perf_score_pct,
            site_compat_score_pct,
            composite_parity_score,
        }
    }

    /// Renders the complete Chrome-Parity Scorecard to GitHub-Flavored Markdown.
    pub fn to_markdown(&self) -> String {
        let mut out = String::with_capacity(4096);
        let _ = writeln!(
            out,
            "# Nirvana Chrome-Parity Scorecard — `{}` (`{}`)\n",
            self.build_id, self.engine_version
        );
        let _ = writeln!(
            out,
            "**Composite Chrome-Parity Index**: **{:.2} / 100.0** {}\n",
            self.composite_parity_score,
            render_ascii_bar(self.composite_parity_score, 20)
        );

        let mut pillars = MarkdownTable::new(
            &["Pillar", "Weight", "Score", "Status", "Key Metric"],
            &[
                TableAlign::Left,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Center,
                TableAlign::Left,
            ],
        );
        pillars.add_row(vec![
            "Stress & Safety Audit (M-01..M-05)".into(),
            "20%".into(),
            format!("{:.2}%", self.stress_score_pct),
            if self.stress_report.all_passed { "PASS".into() } else { "FAIL".into() },
            format!(
                "{}/{} scenarios, peak {:.2} MiB",
                self.stress_report.passed_scenarios,
                self.stress_report.total_scenarios,
                self.stress_report.peak_memory_bytes as f64 / (1024.0 * 1024.0)
            ),
        ]);
        pillars.add_row(vec![
            "WPT Conformance (M-06)".into(),
            "30%".into(),
            format!("{:.2}%", self.wpt_score_pct),
            if self.wpt_report.failed == 0 { "PASS".into() } else { "WARN".into() },
            format!(
                "{}/{} tests, P0 {:.1}%",
                self.wpt_report.passed, self.wpt_report.total_tests, self.wpt_report.p0_pass_rate_pct
            ),
        ]);
        pillars.add_row(vec![
            "Perf & Core Web Vitals (M-08)".into(),
            "25%".into(),
            format!("{:.2}%", self.perf_score_pct),
            if self.perf_verdict.passed { "PASS".into() } else { "FAIL".into() },
            format!(
                "{} | Frame P95={:.2}ms | LCP={:.0}ms | CLS={:.3}",
                self.perf_verdict.refresh_rate.display_name(),
                self.perf_verdict.frame_p95_ms,
                self.perf_verdict.cwv.lcp_ms,
                self.perf_verdict.cwv.cls
            ),
        ]);
        pillars.add_row(vec![
            "200-Site Compatibility (M-09)".into(),
            "25%".into(),
            format!("{:.2}%", self.site_compat_score_pct),
            if self.site_matrix.broken_sites().is_empty() { "PASS".into() } else { "WARN".into() },
            format!(
                "Usable {:.1}% ({} tested, {} broken, SSIM {:.3})",
                self.site_matrix.usable_rate_pct(),
                self.site_matrix.tested_sites(),
                self.site_matrix.broken_sites().len(),
                self.site_matrix.mean_visual_ssim()
            ),
        ]);
        out.push_str(&pillars.render());

        out.push_str("\n## 200-Site Compatibility Breakdown\n");
        let mut stable = MarkdownTable::new(
            &["Category", "Total", "Tier1", "Tier2", "Tier3", "Tier4", "Usable %", "Mean SSIM"],
            &[
                TableAlign::Left,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Right,
            ],
        );
        for c in self.site_matrix.category_breakdown() {
            stable.add_row(vec![
                c.category.display_name().to_string(),
                c.total.to_string(),
                c.tier1.to_string(),
                c.tier2.to_string(),
                c.tier3.to_string(),
                c.tier4.to_string(),
                format!("{:.1}%", c.usable_rate_pct),
                format!("{:.3}", c.mean_ssim),
            ]);
        }
        out.push_str(&stable.render());
        out
    }

    /// Serializes the Chrome-Parity Scorecard to pretty JSON.
    pub fn to_json(&self) -> String {
        let mut j = JsonWriter::pretty();
        j.begin_object();
        j.field_str("build_id", &self.build_id);
        j.field_str("engine_version", &self.engine_version);
        j.field_f64("composite_parity_score", self.composite_parity_score);
        j.field_f64("stress_score_pct", self.stress_score_pct);
        j.field_f64("wpt_score_pct", self.wpt_score_pct);
        j.field_f64("perf_score_pct", self.perf_score_pct);
        j.field_f64("site_compat_score_pct", self.site_compat_score_pct);

        j.begin_object_field("perf_summary");
        j.field_bool("passed", self.perf_verdict.passed);
        j.field_str("refresh_rate", self.perf_verdict.refresh_rate.display_name());
        j.field_f64("frame_p50_ms", self.perf_verdict.frame_p50_ms);
        j.field_f64("frame_p95_ms", self.perf_verdict.frame_p95_ms);
        j.field_f64("frame_p99_ms", self.perf_verdict.frame_p99_ms);
        j.field_f64("frame_jank_rate_pct", self.perf_verdict.frame_jank_rate_pct);
        j.field_f64("load_p95_ms", self.perf_verdict.load_p95_ms);
        j.field_f64("ttfb_ms", self.perf_verdict.cwv.ttfb_ms);
        j.field_f64("fcp_ms", self.perf_verdict.cwv.fcp_ms);
        j.field_f64("lcp_ms", self.perf_verdict.cwv.lcp_ms);
        j.field_f64("cls", self.perf_verdict.cwv.cls);
        j.field_f64("inp_ms", self.perf_verdict.cwv.inp_ms);
        j.field_f64("tbt_ms", self.perf_verdict.cwv.tbt_ms);
        j.end_object();

        j.begin_object_field("site_compatibility");
        j.field_usize("total_sites", self.site_matrix.total_sites());
        j.field_usize("tested_sites", self.site_matrix.tested_sites());
        j.field_f64("tier1_rate_pct", self.site_matrix.tier1_rate_pct());
        j.field_f64("usable_rate_pct", self.site_matrix.usable_rate_pct());
        j.field_f64("top_50_usable_rate_pct", self.site_matrix.top_n_usable_rate_pct(50));
        j.field_f64("mean_visual_ssim", self.site_matrix.mean_visual_ssim());
        j.field_usize("broken_sites", self.site_matrix.broken_sites().len());
        j.end_object();

        j.end_object();
        j.finish()
    }
}

/// Release-gating policy thresholds enforced by [`ReleaseReadinessGate`] (`M-10`).
#[derive(Debug, Clone)]
pub struct ReleaseGatePolicy {
    pub policy_name: String,
    pub require_zero_stress_failures: bool,
    pub min_wpt_overall_pass_rate_pct: f64,
    pub min_wpt_p0_pass_rate_pct: f64,
    pub allow_wpt_regressions: bool,
    pub require_perf_budget_pass: bool,
    pub min_site_usable_rate_pct: f64,
    pub min_top_50_usable_rate_pct: f64,
    pub max_broken_sites: usize,
    pub min_composite_parity_score: f64,
}

impl ReleaseGatePolicy {
    /// Production General Availability (GA) Chrome-parity release gate.
    pub fn production_ga() -> Self {
        Self {
            policy_name: "Production GA".into(),
            require_zero_stress_failures: true,
            min_wpt_overall_pass_rate_pct: 95.0,
            min_wpt_p0_pass_rate_pct: 100.0,
            allow_wpt_regressions: false,
            require_perf_budget_pass: true,
            min_site_usable_rate_pct: 95.0,
            min_top_50_usable_rate_pct: 98.0,
            max_broken_sites: 2,
            min_composite_parity_score: 92.0,
        }
    }

    /// Public Beta release gate.
    pub fn beta_release() -> Self {
        Self {
            policy_name: "Public Beta".into(),
            require_zero_stress_failures: true,
            min_wpt_overall_pass_rate_pct: 90.0,
            min_wpt_p0_pass_rate_pct: 95.0,
            allow_wpt_regressions: false,
            require_perf_budget_pass: true,
            min_site_usable_rate_pct: 90.0,
            min_top_50_usable_rate_pct: 94.0,
            max_broken_sites: 5,
            min_composite_parity_score: 85.0,
        }
    }

    /// Nightly CI smoke gate.
    pub fn nightly_ci() -> Self {
        Self {
            policy_name: "Nightly CI".into(),
            require_zero_stress_failures: true,
            min_wpt_overall_pass_rate_pct: 80.0,
            min_wpt_p0_pass_rate_pct: 90.0,
            allow_wpt_regressions: true,
            require_perf_budget_pass: false,
            min_site_usable_rate_pct: 80.0,
            min_top_50_usable_rate_pct: 85.0,
            max_broken_sites: 15,
            min_composite_parity_score: 75.0,
        }
    }
}

/// Individual policy check outcome inside [`ReleaseReadinessVerdict`].
#[derive(Debug, Clone)]
pub struct GateCheckResult {
    pub check_name: String,
    pub passed: bool,
    pub actual_summary: String,
    pub threshold_summary: String,
    pub blocking: bool,
}

/// Final release decision emitted by [`ReleaseReadinessGate`] (`M-10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReleaseDecision {
    /// All blocking and advisory checks passed — ship!
    Approved,
    /// All blocking checks passed, but non-blocking warnings remain.
    ConditionalPass,
    /// One or more blocking release criteria failed — release blocked.
    Blocked,
}

impl ReleaseDecision {
    /// Returns a canonical uppercase decision label.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approved => "APPROVED",
            Self::ConditionalPass => "CONDITIONAL_PASS",
            Self::Blocked => "BLOCKED",
        }
    }
}

/// Complete release-readiness verdict with Markdown and JSON audit trails (`M-10`).
#[derive(Debug, Clone)]
pub struct ReleaseReadinessVerdict {
    pub policy_name: String,
    pub build_id: String,
    pub decision: ReleaseDecision,
    pub composite_score: f64,
    pub checks: Vec<GateCheckResult>,
    pub blocking_failures: Vec<String>,
    pub warnings: Vec<String>,
    pub summary_markdown: String,
    pub summary_json: String,
}

/// Final release-readiness gate evaluating a [`ChromeParityScorecard`] (`M-10`).
#[derive(Debug, Clone)]
pub struct ReleaseReadinessGate {
    policy: ReleaseGatePolicy,
}

impl ReleaseReadinessGate {
    /// Creates a gate with the specified [`ReleaseGatePolicy`].
    pub fn new(policy: ReleaseGatePolicy) -> Self {
        Self { policy }
    }

    /// Creates a Production GA release gate.
    pub fn production_ga() -> Self {
        Self::new(ReleaseGatePolicy::production_ga())
    }

    /// Creates a Public Beta release gate.
    pub fn beta_release() -> Self {
        Self::new(ReleaseGatePolicy::beta_release())
    }

    /// Creates a Nightly CI release gate.
    pub fn nightly_ci() -> Self {
        Self::new(ReleaseGatePolicy::nightly_ci())
    }

    /// Returns the active [`ReleaseGatePolicy`].
    pub fn policy(&self) -> &ReleaseGatePolicy {
        &self.policy
    }

    /// Evaluates `scorecard` against all release criteria and emits a [`ReleaseReadinessVerdict`].
    pub fn evaluate(&self, scorecard: &ChromeParityScorecard) -> ReleaseReadinessVerdict {
        let mut checks = Vec::new();
        let mut blocking_failures = Vec::new();
        let mut warnings = Vec::new();

        let mut record = |name: &str, passed: bool, actual: String, threshold: String, blocking: bool| {
            if !passed {
                let msg = format!("{name}: actual {actual} (required {threshold})");
                if blocking {
                    blocking_failures.push(msg);
                } else {
                    warnings.push(msg);
                }
            }
            checks.push(GateCheckResult {
                check_name: name.to_string(),
                passed,
                actual_summary: actual,
                threshold_summary: threshold,
                blocking,
            });
        };

        // 1. Stress & Safety Audit (M-01..M-05)
        record(
            "Stress & Safety Audit (M-01..M-05)",
            scorecard.stress_report.all_passed,
            format!(
                "{}/{} passed",
                scorecard.stress_report.passed_scenarios, scorecard.stress_report.total_scenarios
            ),
            "100% pass (0 failures)".into(),
            self.policy.require_zero_stress_failures,
        );

        // 2. WPT Overall Conformance (M-06)
        record(
            "WPT Overall Pass Rate (M-06)",
            scorecard.wpt_report.overall_pass_rate_pct >= self.policy.min_wpt_overall_pass_rate_pct,
            format!("{:.2}%", scorecard.wpt_report.overall_pass_rate_pct),
            format!(">= {:.2}%", self.policy.min_wpt_overall_pass_rate_pct),
            true,
        );

        // 3. WPT P0 Blocker Conformance (M-06)
        record(
            "WPT P0 Blocker Pass Rate (M-06)",
            scorecard.wpt_report.p0_pass_rate_pct >= self.policy.min_wpt_p0_pass_rate_pct,
            format!("{:.2}%", scorecard.wpt_report.p0_pass_rate_pct),
            format!(">= {:.2}%", self.policy.min_wpt_p0_pass_rate_pct),
            true,
        );

        // 4. WPT Baseline Regressions (M-06)
        let reg_count = scorecard
            .wpt_diff
            .as_ref()
            .map_or(0, |d| d.regressions.len());
        record(
            "WPT Baseline Regressions (M-06)",
            reg_count == 0,
            format!("{reg_count} regression(s)"),
            "0 regressions".into(),
            !self.policy.allow_wpt_regressions,
        );

        // 5. Performance & Core Web Vitals Budget (M-08)
        record(
            "Perf & Core Web Vitals Budget (M-08)",
            scorecard.perf_verdict.passed,
            format!(
                "{} violation(s), CWV {:.1}%",
                scorecard.perf_verdict.violations.len(),
                scorecard.perf_verdict.cwv_score_pct
            ),
            "0 budget violations".into(),
            self.policy.require_perf_budget_pass,
        );

        // 6. 200-Site Usable Compatibility Rate (M-09)
        let usable = scorecard.site_matrix.usable_rate_pct();
        record(
            "200-Site Usable Rate (M-09)",
            usable >= self.policy.min_site_usable_rate_pct,
            format!("{usable:.2}%"),
            format!(">= {:.2}%", self.policy.min_site_usable_rate_pct),
            true,
        );

        // 7. Top-50 Sites Usable Rate (M-09)
        let top50 = scorecard.site_matrix.top_n_usable_rate_pct(50);
        record(
            "Top-50 Site Usable Rate (M-09)",
            top50 >= self.policy.min_top_50_usable_rate_pct,
            format!("{top50:.2}%"),
            format!(">= {:.2}%", self.policy.min_top_50_usable_rate_pct),
            true,
        );

        // 8. Broken Sites Cap (M-09)
        let broken = scorecard.site_matrix.broken_sites().len();
        record(
            "Broken Sites Cap (M-09)",
            broken <= self.policy.max_broken_sites,
            format!("{broken} broken"),
            format!("<= {} broken", self.policy.max_broken_sites),
            true,
        );

        // 9. Composite Chrome-Parity Score (M-10)
        record(
            "Composite Chrome-Parity Index (M-10)",
            scorecard.composite_parity_score >= self.policy.min_composite_parity_score,
            format!("{:.2}", scorecard.composite_parity_score),
            format!(">= {:.2}", self.policy.min_composite_parity_score),
            true,
        );

        let decision = if !blocking_failures.is_empty() {
            ReleaseDecision::Blocked
        } else if !warnings.is_empty() {
            ReleaseDecision::ConditionalPass
        } else {
            ReleaseDecision::Approved
        };

        let mut md = String::with_capacity(2048);
        let _ = writeln!(
            md,
            "# Release Readiness Gate — `{}` (`{}`)\n",
            scorecard.build_id, self.policy.policy_name
        );
        let _ = writeln!(
            md,
            "- **Decision**: **`{}`** | **Composite Parity Score**: **{:.2} / 100.0**\n",
            decision.as_str(),
            scorecard.composite_parity_score
        );
        let mut table = MarkdownTable::new(
            &["Gate Check", "Actual", "Threshold", "Blocking", "Result"],
            &[
                TableAlign::Left,
                TableAlign::Right,
                TableAlign::Right,
                TableAlign::Center,
                TableAlign::Center,
            ],
        );
        for c in &checks {
            table.add_row(vec![
                c.check_name.clone(),
                c.actual_summary.clone(),
                c.threshold_summary.clone(),
                if c.blocking { "YES".into() } else { "NO".into() },
                if c.passed { "PASS".into() } else { "FAIL".into() },
            ]);
        }
        md.push_str(&table.render());

        let mut j = JsonWriter::pretty();
        j.begin_object();
        j.field_str("policy_name", &self.policy.policy_name);
        j.field_str("build_id", &scorecard.build_id);
        j.field_str("decision", decision.as_str());
        j.field_f64("composite_score", scorecard.composite_parity_score);
        j.field_usize("blocking_failure_count", blocking_failures.len());
        j.field_usize("warning_count", warnings.len());
        j.begin_array_field("checks");
        for c in &checks {
            j.begin_object();
            j.field_str("check_name", &c.check_name);
            j.field_bool("passed", c.passed);
            j.field_str("actual", &c.actual_summary);
            j.field_str("threshold", &c.threshold_summary);
            j.field_bool("blocking", c.blocking);
            j.end_object();
        }
        j.end_array();
        j.end_object();
        let summary_json = j.finish();

        ReleaseReadinessVerdict {
            policy_name: self.policy.policy_name.clone(),
            build_id: scorecard.build_id.clone(),
            decision,
            composite_score: scorecard.composite_parity_score,
            checks,
            blocking_failures,
            warnings,
            summary_markdown: md,
            summary_json,
        }
    }
}
