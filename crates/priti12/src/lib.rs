//! priti12: Nirvana's own JavaScript engine.
//!
//! Built in stages (see `docs/plans/own-js-engine.md`): the lexer and parser come
//! first, then the bytecode compiler, the interpreter, the object model, the garbage
//! collector and the built-in library. Every stage is checked against test262 and
//! the page harness before the next one starts.

pub mod ast;
pub mod name;
pub mod bigint;
pub mod builtins;
pub mod bytecode;
pub mod collections;
pub mod compiler;
pub mod date;
pub mod es_conformance;
pub mod gc;
pub mod gc_stress;
pub mod heap;
pub mod intl;
pub mod iterator_helpers;
pub mod jit;
pub mod jit_ic_spec;
pub mod atomics;
pub mod disposal;
pub mod lexer;
mod module_graph;
pub mod numconv;
#[cfg(feature = "op-stats")]
pub mod op_stats;
pub mod parser;
pub mod proxy;
pub mod regexp;
pub mod runtime_polish;
pub mod unicode_tables;
pub mod normalize;
#[rustfmt::skip]
pub mod normalize_tables;
pub mod span;
pub mod stack;
pub mod token;
pub mod typed_array;
pub mod typed_array_proto;
pub mod set_methods;
pub mod weak_refs;
pub mod proxy_invariants;
pub mod base64;
pub mod shadow_realm;
pub mod shared_memory;
pub mod ssa_regalloc;
pub mod temporal;
pub mod value;
pub mod vm;
pub mod yield_star;

pub use lexer::{LexError, Lexer};
pub use parser::{ParseError, Parser, parse_module, parse_script};
pub use span::Span;
pub use token::{Token, TokenKind};
pub use value::Value;
pub use heap::ObjRef;
pub use shared_memory::SharedMemory;
pub use vm::{HostProp, ModuleHost, RootProvider, Vm};
