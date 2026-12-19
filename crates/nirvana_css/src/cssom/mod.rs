//! The CSS Object Model's parsing and serialization core: a value-preserving CSS
//! Syntax 3 tokenizer, a selector parser and serializer, property grammars with
//! canonical value serialization, shorthand expansion, declaration blocks, media lists
//! and the rule tree behind `CSSStyleSheet`.

pub mod absolutize;
pub mod declarations;
pub mod media;
pub mod properties;
pub mod rules;
pub mod selectors;
pub mod shorthands;
pub mod supports;
pub mod syntax;
pub mod values;
