#![forbid(unsafe_code)]

pub mod ast;
pub mod calc;
pub mod color4;
pub mod container_query;
pub mod parser;
pub mod selectors_v4;
pub mod shadow;
pub mod token;
pub mod tokenizer;

pub use parser::{parse_css, parse_inline_declarations};

use std::sync::atomic::{AtomicBool, Ordering};

static PREFERS_DARK: AtomicBool = AtomicBool::new(false);

/// The user's colour scheme (`prefers-color-scheme`), from the system theme. Read when
/// media queries and `color-scheme` are evaluated, so set it before loading a page.
pub fn set_prefers_dark(dark: bool) {
    PREFERS_DARK.store(dark, Ordering::Relaxed);
}

pub fn prefers_dark() -> bool {
    PREFERS_DARK.load(Ordering::Relaxed)
}
