//! Pattern syntax tree produced by [`super::parser`] and consumed by [`super::compile`].

use super::charset::CharSet;

/// Flags that can change inside a pattern through modifier groups `(?ims-ims:...)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopedFlags {
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssertKind {
    Start,
    End,
    WordBoundary,
    NotWordBoundary,
}

/// A class that may contain strings (only with the `v` flag).
#[derive(Clone, Debug, Default)]
pub struct ClassSet {
    pub chars: CharSet,
    /// Members of length 0 or >= 2 code points.
    pub strings: Vec<Vec<u32>>,
}

impl ClassSet {
    pub fn from_chars(chars: CharSet) -> Self {
        Self { chars, strings: Vec::new() }
    }

    pub fn may_contain_strings(&self) -> bool {
        !self.strings.is_empty()
    }

    pub fn add_string(&mut self, s: Vec<u32>) {
        if s.len() == 1 {
            self.chars.add(s[0]);
        } else if !self.strings.contains(&s) {
            self.strings.push(s);
        }
    }

    pub fn union(&mut self, other: ClassSet) {
        self.chars.add_set(&other.chars);
        for s in other.strings {
            if !self.strings.contains(&s) {
                self.strings.push(s);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Node {
    Empty,
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    /// A literal code unit (non-Unicode mode) or code point.
    Char(u32),
    /// `.`
    Dot,
    /// A character class or class escape. The set is final: negation and (when the
    /// `i` flag is in effect) case closure were applied by the parser.
    Class(ClassSet),
    Assert(AssertKind),
    Group { index: usize, body: Box<Node> },
    /// `(?:...)`, optionally with modifiers.
    NonCap { mods: Option<(ScopedFlags, ScopedFlags)>, body: Box<Node> },
    Repeat { body: Box<Node>, min: u64, max: Option<u64>, greedy: bool, first_cap: usize, end_cap: usize },
    /// Backreference to one group, or to every group sharing a (duplicate) name.
    Backref(Vec<usize>),
    /// Named backreference resolved after parsing (forward references).
    NamedBackref(String),
    Look { ahead: bool, negative: bool, body: Box<Node> },
}

impl Node {
    /// Iteratively drops deep trees so a pathological pattern cannot overflow the stack.
    pub fn children_mut(&mut self) -> Vec<Node> {
        match self {
            Node::Seq(v) | Node::Alt(v) => std::mem::take(v),
            Node::Group { body, .. } | Node::NonCap { body, .. } | Node::Repeat { body, .. } | Node::Look { body, .. } => {
                vec![std::mem::replace(&mut **body, Node::Empty)]
            }
            _ => Vec::new(),
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let mut pending = self.children_mut();
        while let Some(mut n) = pending.pop() {
            pending.extend(n.children_mut());
        }
    }
}
