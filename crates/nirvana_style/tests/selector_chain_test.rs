//! Combinator matching against a plain reference matcher on random trees and selectors, and
//! selectors that used to take exponential time on deep pages.
use nirvana_core::arena::Id;
use nirvana_css::ast::{Combinator, Selector, SimpleSelector};
use nirvana_css::parser::parse_css;
use nirvana_dom::node::Node;
use nirvana_dom::{DomTree, NodeType};
use nirvana_style::matcher::matches_selector;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[(self.next() % items.len() as u64) as usize]
    }
}

const TAGS: &[&str] = &["div", "span", "p", "a"];
const CLASSES: &[&str] = &["x", "y", "z"];

fn random_tree(rng: &mut Rng, n: usize) -> (DomTree, Vec<Id<Node>>) {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let mut elems: Vec<Id<Node>> = Vec::new();
    for _ in 0..n {
        let el = tree.create_element(rng.pick(TAGS));
        let classes: Vec<&str> = CLASSES.iter().copied().filter(|_| rng.next().is_multiple_of(3)).collect();
        if !classes.is_empty() {
            tree.set_attribute(el, "class", &classes.join(" ")).unwrap();
        }
        // Parent: mostly a recent element, so the tree gets both depth and siblings.
        let parent = if elems.is_empty() || rng.next().is_multiple_of(10) {
            root
        } else {
            let back = (rng.next() % 4) as usize;
            elems[elems.len() - 1 - back.min(elems.len() - 1)]
        };
        tree.append_child(parent, el).unwrap();
        // Text between elements must not count as a sibling.
        if rng.next().is_multiple_of(4) {
            let t = tree.create_text("t");
            tree.append_child(parent, t).unwrap();
        }
        elems.push(el);
    }
    (tree, elems)
}

fn random_compound(rng: &mut Rng) -> String {
    match rng.next() % 4 {
        0 => rng.pick(TAGS).to_string(),
        1 => format!(".{}", rng.pick(CLASSES)),
        2 => format!("{}.{}", rng.pick(TAGS), rng.pick(CLASSES)),
        _ => "*".to_string(),
    }
}

fn random_selector(rng: &mut Rng) -> String {
    let mut s = random_compound(rng);
    for _ in 0..(rng.next() % 5) {
        let comb = [" ", " > ", " + ", " ~ "][(rng.next() % 4) as usize];
        s = format!("{}{comb}{s}", random_compound(rng));
    }
    s
}

fn is_element(dom: &DomTree, id: Id<Node>) -> bool {
    dom.node_type(id) == Some(NodeType::Element)
}

fn ref_compound(dom: &DomTree, id: Id<Node>, simple: &[SimpleSelector]) -> bool {
    is_element(dom, id)
        && simple.iter().all(|s| match s {
            SimpleSelector::Universal => true,
            SimpleSelector::Tag(t) => dom.tag_name(id).is_some_and(|n| n.eq_ignore_ascii_case(t)),
            SimpleSelector::Class(c) => dom
                .get_attribute(id, "class")
                .is_some_and(|v| v.split_ascii_whitespace().any(|x| x == c)),
            other => panic!("reference matcher doesn't know {other:?}"),
        })
}

fn prev_elem(dom: &DomTree, id: Id<Node>) -> Option<Id<Node>> {
    let mut cur = dom.get_node(id)?.prev_sibling;
    while let Some(s) = cur {
        if is_element(dom, s) {
            return Some(s);
        }
        cur = dom.get_node(s)?.prev_sibling;
    }
    None
}

/// Tries every candidate for every combinator: obviously right, exponentially slow.
fn ref_chain(dom: &DomTree, cur: Id<Node>, sel: &Selector, idx: usize) -> bool {
    let Some(seg) = sel.ancestors.get(idx) else { return true };
    let mut cands = Vec::new();
    match seg.combinator {
        Combinator::Child => cands.extend(dom.parent(cur).filter(|p| is_element(dom, *p))),
        Combinator::Descendant => {
            let mut c = dom.parent(cur);
            while let Some(a) = c {
                if is_element(dom, a) {
                    cands.push(a);
                }
                c = dom.parent(a);
            }
        }
        Combinator::NextSibling => cands.extend(prev_elem(dom, cur)),
        Combinator::SubsequentSibling => {
            let mut c = prev_elem(dom, cur);
            while let Some(s) = c {
                cands.push(s);
                c = prev_elem(dom, s);
            }
        }
    }
    cands
        .into_iter()
        .any(|c| ref_compound(dom, c, &seg.simple_selectors) && ref_chain(dom, c, sel, idx + 1))
}

fn ref_matches(dom: &DomTree, id: Id<Node>, sel: &Selector) -> bool {
    ref_compound(dom, id, &sel.simple_selectors) && ref_chain(dom, id, sel, 0)
}

#[test]
fn combinators_agree_with_a_brute_force_matcher() {
    let mut rng = Rng(0x5eed_1234);
    let mut checked = 0;
    let mut matched = 0;
    for _ in 0..40 {
        let (tree, elems) = random_tree(&mut rng, 120);
        for _ in 0..60 {
            let text = random_selector(&mut rng);
            let sheet = parse_css(&format!("{text} {{ color: red }}"));
            let sel = &sheet.rules[0].selectors[0];
            for &el in &elems {
                let want = ref_matches(&tree, el, sel);
                assert_eq!(matches_selector(el, sel, &tree), want, "selector `{text}`");
                checked += 1;
                matched += want as usize;
            }
        }
    }
    assert!(matched > checked / 50 && matched < checked, "{matched} of {checked}");
}

fn deep_chain(depth: usize, leaf: &str) -> (DomTree, Id<Node>) {
    let mut tree = DomTree::new();
    let mut parent = tree.root_id();
    for _ in 0..depth {
        let d = tree.create_element("div");
        tree.append_child(parent, d).unwrap();
        parent = d;
    }
    let leaf = tree.create_element(leaf);
    tree.append_child(parent, leaf).unwrap();
    (tree, leaf)
}

#[test]
fn many_descendant_combinators_on_a_deep_page_fail_fast() {
    let (tree, leaf) = deep_chain(400, "span");
    // The top compound never matches, so a naive matcher tries every way to place the
    // other nine `div`s among 400 ancestors before giving up.
    let sheet = parse_css(".nope div div div div div div div div div span { color: red }");
    let t = std::time::Instant::now();
    assert!(!matches_selector(leaf, &sheet.rules[0].selectors[0], &tree));
    assert!(t.elapsed().as_millis() < 1000, "{:?}", t.elapsed());

    let sheet = parse_css("div div div div div div div div div div span { color: red }");
    assert!(matches_selector(leaf, &sheet.rules[0].selectors[0], &tree));
}

#[test]
fn sibling_and_descendant_mixes_on_wide_deep_pages_fail_fast() {
    // 60 levels, each with 30 siblings before the path continues.
    let mut tree = DomTree::new();
    let mut parent = tree.root_id();
    for _ in 0..60 {
        for _ in 0..30 {
            let s = tree.create_element("p");
            tree.append_child(parent, s).unwrap();
        }
        let d = tree.create_element("div");
        tree.append_child(parent, d).unwrap();
        parent = d;
    }
    let leaf = tree.create_element("a");
    tree.append_child(parent, leaf).unwrap();
    let sheet = parse_css(".nope ~ p div ~ p div p ~ div a { color: red }");
    let t = std::time::Instant::now();
    assert!(!matches_selector(leaf, &sheet.rules[0].selectors[0], &tree));
    assert!(t.elapsed().as_millis() < 1000, "{:?}", t.elapsed());
    let sheet = parse_css("p ~ div p ~ div a { color: red }");
    assert!(matches_selector(leaf, &sheet.rules[0].selectors[0], &tree));
}
