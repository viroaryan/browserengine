//! Backwards-compatible re-exports from the modular [`crate::dom`] package.

pub use crate::dom::{
    collect_text_content, create_element_object, get_style_property, init_dom,
    serialize_inner_html, set_inner_html, set_style_property, set_text_content, DomHandle,
    ScrollIntent, SharedDom,
};
