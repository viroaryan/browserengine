//! Whether moving `:hover` from one element to another can change any computed style.
//!
//! A tap moves the hover to the tapped element (touch browsers keep it there). Only the
//! elements whose `:hover` state flips (the inclusive ancestors of one of the two elements
//! and not of the other) can start or stop matching a compound selector that holds
//! `:hover`, and only if the rest of that compound matches them. When no such compound
//! matches any of them, every selector matches exactly as before and the styles stay the
//! same, so the engine can skip the restyle and relayout a tap would otherwise cost.

use crate::matcher::matches_compound_pub;
use nirvana_core::arena::Id;
use nirvana_css::ast::{Selector, SimpleSelector, StyleSheet};
use nirvana_dom::node::{Node, NodeType};
use nirvana_dom::tree::DomTree;

/// The compound selectors that hold `:hover`, from a set of style sheets (the user-agent
/// sheet included), without the `:hover` itself and without pseudo-elements.
#[derive(Debug, Clone, Default)]
pub struct HoverSelectors {
    compounds: Vec<Vec<SimpleSelector>>,
    /// `:hover` inside `:is()`, `:where()`, `:not()`, `:has()` or another functional
    /// pseudo-class, or in an `@scope` bound: not worked out here, so any change counts.
    opaque: bool,
}

fn mentions_hover(simple: &SimpleSelector) -> bool {
    match simple {
        SimpleSelector::PseudoClass(p) => p == "hover" || p.to_ascii_lowercase().contains("hover"),
        SimpleSelector::Is(list) | SimpleSelector::Where(list) | SimpleSelector::Not(list) => {
            list.iter().any(selector_mentions_hover)
        }
        SimpleSelector::Has(rels) => rels.iter().any(|r| selector_mentions_hover(&r.selector)),
        _ => false,
    }
}

fn selector_mentions_hover(sel: &Selector) -> bool {
    sel.simple_selectors.iter().any(mentions_hover)
        || sel.ancestors.iter().any(|seg| seg.simple_selectors.iter().any(mentions_hover))
}

impl HoverSelectors {
    /// Collects the `:hover` compounds of `ua` and `sheets`.
    pub fn collect(ua: &StyleSheet, sheets: &[&StyleSheet]) -> Self {
        let mut out = Self::default();
        for sheet in std::iter::once(ua).chain(sheets.iter().copied()) {
            for rule in &sheet.rules {
                if let Some(scopes) = &rule.scope
                    && scopes.iter().any(|s| {
                        s.root.iter().chain(s.limit.iter()).flatten().any(selector_mentions_hover)
                    })
                {
                    out.opaque = true;
                }
                for sel in &rule.selectors {
                    let compounds = std::iter::once(&sel.simple_selectors)
                        .chain(sel.ancestors.iter().map(|seg| &seg.simple_selectors));
                    for compound in compounds {
                        let plain = compound.iter().any(|s| matches!(s, SimpleSelector::PseudoClass(p) if p == "hover"));
                        let other = compound
                            .iter()
                            .any(|s| mentions_hover(s) && !matches!(s, SimpleSelector::PseudoClass(p) if p == "hover"));
                        if other {
                            out.opaque = true;
                        }
                        if plain {
                            out.compounds.push(
                                compound
                                    .iter()
                                    .filter(|s| match s {
                                        SimpleSelector::PseudoClass(p) => p != "hover" && !p.starts_with(':'),
                                        _ => true,
                                    })
                                    .cloned()
                                    .collect(),
                            );
                        }
                    }
                }
            }
        }
        out
    }

    /// True when moving the hover from `old` to `new` may change a computed style.
    pub fn change_may_restyle(&self, dom: &DomTree, old: Option<Id<Node>>, new: Option<Id<Node>>) -> bool {
        if old == new {
            return false;
        }
        if self.opaque {
            return true;
        }
        if self.compounds.is_empty() {
            return false;
        }
        let chain = |start: Option<Id<Node>>| {
            let mut v = Vec::new();
            let mut cur = start;
            while let Some(id) = cur {
                if v.len() > 100_000 {
                    break;
                }
                v.push(id);
                cur = dom.parent(id);
            }
            v
        };
        let (a, b) = (chain(old), chain(new));
        let flipped = a.iter().filter(|id| !b.contains(id)).chain(b.iter().filter(|id| !a.contains(id)));
        for &id in flipped {
            if dom.node_type(id) != Some(NodeType::Element) {
                continue;
            }
            if self.compounds.iter().any(|c| matches_compound_pub(id, c, dom)) {
                return true;
            }
        }
        false
    }
}
