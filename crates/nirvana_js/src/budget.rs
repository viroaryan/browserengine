//! Cooperative per-frame script budget for runaway-page containment.
//!
//! A [`ScriptBudget`] is created once per document load (one frame lifecycle) and is
//! consumed by every script the engine executes. It combines three limits:
//!
//! * a wall-clock deadline,
//! * a total loop-iteration allowance, and
//! * a maximum number of script executions.
//!
//! Before every execution the remaining allowance is armed in priti12 as a tick budget
//! (ticks are counted at calls and loop back-edges) together with the wall-clock
//! deadline: a `while (true)` script ends with `RangeError: script terminated` long
//! before the page deadline, while normal scripts finish untouched. When the budget is
//! spent, further scripts are skipped instead of run, and the already applied DOM
//! mutations survive — the page renders partially rather than being lost.

use std::time::{Duration, Instant};

/// Why a script was refused or aborted by the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetAbort {
    /// The frame wall-clock deadline has passed.
    Deadline,
    /// The frame loop-iteration allowance is exhausted.
    Iterations,
    /// The frame script-count allowance is exhausted.
    Scripts,
}

impl BudgetAbort {
    /// Returns a short stable label used in telemetry and error strings.
    pub fn label(self) -> &'static str {
        match self {
            BudgetAbort::Deadline => "deadline",
            BudgetAbort::Iterations => "iterations",
            BudgetAbort::Scripts => "scripts",
        }
    }
}

impl std::fmt::Display for BudgetAbort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "script budget exhausted ({})", self.label())
    }
}

/// Loop iterations granted per millisecond of remaining wall-clock time.
///
/// A loop iteration costs well under a microsecond for typical page scripts, so this
/// ratio leaves normal code unlimited in practice while stopping a runaway loop within a
/// small multiple of the remaining deadline.
const ITERATIONS_PER_MILLI: u64 = 1_500;

/// Hard floor of iterations charged per completed script.
const MIN_ITERATIONS_PER_SCRIPT: u64 = 20_000;

/// Cap for a single script invocation so an infinite loop still aborts quickly while real
/// SPA bundles (Polymer, React, Closure) get enough headroom to hydrate.
const MAX_ITERATIONS_PER_SCRIPT: u64 = 2_500_000;

/// Fixed defaults used when a caller has no profile-specific numbers.
pub const DEFAULT_FRAME_DEADLINE_MS: u64 = 3_000;
pub const DEFAULT_FRAME_ITERATIONS: u64 = 10_000_000;
pub const DEFAULT_FRAME_SCRIPTS: u32 = 128;

/// The consumption state of one frame's script budget.
#[derive(Debug, Clone)]
pub struct ScriptBudget {
    deadline: Instant,
    deadline_ms: u64,
    iterations_left: u64,
    scripts_left: u32,
    aborted: Option<BudgetAbort>,
    /// Wall time a script that has started may always use, however little of the slice
    /// is left: a slice decides whether a script starts, while a running script is only
    /// stopped as a runaway, because cutting it off mid-way leaves the page half-updated.
    run_floor_ms: u64,
}

impl ScriptBudget {
    /// Creates a budget with an explicit deadline and iteration/script allowances.
    pub fn new(deadline_ms: u64, iterations: u64, scripts: u32) -> Self {
        let deadline_ms = deadline_ms.clamp(1, 60_000);
        Self {
            deadline: Instant::now() + Duration::from_millis(deadline_ms),
            deadline_ms,
            iterations_left: iterations.max(MIN_ITERATIONS_PER_SCRIPT),
            scripts_left: scripts.max(1),
            aborted: None,
            run_floor_ms: 0,
        }
    }

    /// Lets every script this budget starts run for at least `ms` of wall time.
    pub fn with_run_floor(mut self, ms: u64) -> Self {
        self.run_floor_ms = ms.min(60_000);
        self
    }

    /// Wall-clock milliseconds a script starting now may run before it counts as a
    /// runaway: the rest of the slice, but never less than the run floor.
    pub fn run_deadline_ms(&self) -> u64 {
        self.remaining_ms().max(self.run_floor_ms).max(1)
    }

    /// Creates a budget with the crate defaults.
    pub fn standard() -> Self {
        Self::new(
            DEFAULT_FRAME_DEADLINE_MS,
            DEFAULT_FRAME_ITERATIONS,
            DEFAULT_FRAME_SCRIPTS,
        )
    }

    /// Creates a budget derived from a millisecond deadline.
    pub fn from_deadline(deadline_ms: u64) -> Self {
        let iterations = deadline_ms.saturating_mul(ITERATIONS_PER_MILLI);
        Self::new(deadline_ms, iterations, DEFAULT_FRAME_SCRIPTS)
    }

    /// Returns how the budget was exhausted, if it was.
    pub fn abort_reason(&self) -> Option<BudgetAbort> {
        self.aborted
    }

    /// Returns whether the budget is spent.
    pub fn is_exhausted(&self) -> bool {
        self.aborted.is_some()
    }

    /// Returns the configured wall-clock deadline in milliseconds.
    pub fn deadline_ms(&self) -> u64 {
        self.deadline_ms
    }

    /// Returns the remaining wall-clock milliseconds (saturating at zero).
    pub fn remaining_ms(&self) -> u64 {
        self.deadline.saturating_duration_since(Instant::now()).as_millis() as u64
    }

    /// Checks the budget before running a script and reserves its iteration slice.
    ///
    /// Returns the loop-iteration limit to install for this script, or the abort reason
    /// when the frame may no longer run code.
    pub fn reserve_script(&mut self) -> Result<u64, BudgetAbort> {
        if let Some(reason) = self.aborted {
            return Err(reason);
        }
        if self.scripts_left == 0 {
            self.aborted = Some(BudgetAbort::Scripts);
            return Err(BudgetAbort::Scripts);
        }
        if self.iterations_left == 0 {
            self.aborted = Some(BudgetAbort::Iterations);
            return Err(BudgetAbort::Iterations);
        }
        let remaining_ms = self.remaining_ms();
        if remaining_ms == 0 {
            self.aborted = Some(BudgetAbort::Deadline);
            return Err(BudgetAbort::Deadline);
        }

        // Give every script generous headroom up to the remaining frame budget (capped so a
        // runaway `while (true)` still trips quickly) rather than dividing across 200+ scripts
        // and starving real SPA bundles down to 20k iterations.
        let slice = self
            .iterations_left
            .min(MAX_ITERATIONS_PER_SCRIPT)
            .max(MIN_ITERATIONS_PER_SCRIPT.min(self.iterations_left));
        self.iterations_left = self.iterations_left.saturating_sub(MIN_ITERATIONS_PER_SCRIPT);
        self.scripts_left -= 1;

        Ok(slice)
    }

    /// Records that a script consumed its whole slice or overran the deadline.
    ///
    /// `aborted_by_runtime` is true when the engine stopped the script for running past
    /// its granted ticks or the deadline.
    pub fn finish_script(&mut self, aborted_by_runtime: bool) {
        if aborted_by_runtime {
            self.iterations_left = 0;
            self.aborted = Some(BudgetAbort::Iterations);
            return;
        }
        if self.remaining_ms() == 0 {
            self.aborted = Some(BudgetAbort::Deadline);
        }
    }
}

impl Default for ScriptBudget {
    fn default() -> Self {
        Self::standard()
    }
}
