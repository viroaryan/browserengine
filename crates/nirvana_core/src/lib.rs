//! Core primitives for Nirvana Browser Engine.
#![forbid(unsafe_code)]

pub mod arena;
pub mod brotli;
pub mod brotli_enc;
mod brotli_tables;
pub mod color;
pub mod colorspace;
pub mod geometry;
pub mod radii;
pub mod sticky;
pub mod inflate;
pub mod media_embed;
pub mod media_source;
pub mod wpt_stress_harness;

pub use arena::{Arena, Id, IdBuildHasher, IdHasher, IdMap};
pub use color::{ColorError, Rgba};
pub use geometry::{Point, Rect, Size};
pub use radii::Radii;
pub use wpt_stress_harness::{
    ChromeParityScorecard, CompatibilityTier, CoordSafetyVerifier, CoreWebVitals,
    DeepTreeGenerator, HostileCssGenerator, LatencyHistogram, MemoryBudgetAuditor,
    PerfBudgetGate, RefreshRateTier, RegressionDiff, ReleaseDecision, ReleaseReadinessGate,
    SiteCategory, SiteCompatibilityMatrix, StressAuditReport, StressAuditSuite, StressScenario,
    WptBaseline, WptCategory, WptDashboardGenerator, WptOutcome, WptRunReport, WptSuiteRegistry,
    WptTestCase,
};
