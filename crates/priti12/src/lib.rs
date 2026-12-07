//! priti12: Nirvana's own JavaScript engine.
//!
//! Built in stages (see `docs/plans/own-js-engine.md`): the lexer and parser come
//! first, then the bytecode compiler, the interpreter, the object model, the garbage
//! collector and the built-in library. Every stage is checked against test262 and
//! the page harness before the next one starts.

pub mod ast;
pub mod lexer;
pub mod parser;
pub mod span;
pub mod token;

pub use lexer::{LexError, Lexer};
pub use parser::{ParseError, Parser, parse_module, parse_script};
pub use span::Span;
pub use token::{Token, TokenKind};
