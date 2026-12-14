//! Android embedding layer: engine, JNI bridge, sandbox telemetry, tab session,
//! and surface blitting.
//!
//! Safe modules keep `unsafe_code` forbidden. The crate root only *denies* it so
//! the JNI bridge (`jni_api`), the Android `__android_log_print` hook, and the
//! sandbox probes, which are inherently FFI, can opt back in with
//! `#![allow(unsafe_code)]`.
#![deny(unsafe_code)]

pub mod compositor;
pub mod engine;
mod gpu_paint;
pub mod hit_test;
pub mod ime_pointer;
pub mod interaction;
pub mod jni_api;
pub mod loading_metrics;
mod mse_jni;
mod platform_codec;
pub mod sandbox;
pub mod surface;
pub mod tabs;

pub use engine::NirvanaEngine;
pub use hit_test::HitTestResult;
pub use sandbox::{BudgetLimits, ResourceBudget, SandboxProfile};
pub use surface::blit_rgba_to_buffer;
pub use tabs::{HistoryEntry, Selection, Tab, TabId, TabManager};
