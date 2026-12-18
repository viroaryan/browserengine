//! Live ranges kept by the tree itself (WHATWG DOM §5.3 "live range pre-remove steps",
//! "insert", "replace data", "split a Text node" and "normalize"): every mutation through
//! `DomTree` moves the boundary points of every registered range.

use nirvana_dom::{BoundaryPoint, DomError, DomTree, NodeId, Range};

fn point(n: NodeId, o: usize) -> BoundaryPoint {
    BoundaryPoint::new(n, o)
}

fn live(tree: &mut DomTree, s: (NodeId, usize), e: (NodeId, usize)) -> u64 {
    tree.live_ranges_mut().insert(Range::from_points(point(s.0, s.1), point(e.0, e.1)))
}

fn bounds(tree: &DomTree, id: u64) -> (NodeId, usize, NodeId, usize) {
    let r = tree.live_ranges().get(id).expect("range is registered");
    (r.start_container(), r.start_offset(), r.end_container(), r.end_offset())
}

/// `<div>` holding three `<span>`s, appended under the document root.
fn three_children() -> (DomTree, NodeId, [NodeId; 3]) {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let div = tree.create_element("div");
    tree.append_child(root, div).unwrap();
    let kids = [tree.create_element("span"), tree.create_element("span"), tree.create_element("span")];
    for k in kids {
        tree.append_child(div, k).unwrap();
    }
    (tree, div, kids)
}

#[test]
fn inserting_before_a_boundary_shifts_it() {
    let (mut tree, div, kids) = three_children();
    let r = live(&mut tree, (div, 1), (div, 3));
    let extra = tree.create_element("b");
    tree.insert_before(div, extra, Some(kids[0])).unwrap();
    assert_eq!(bounds(&tree, r), (div, 2, div, 4));
}

#[test]
fn inserting_at_a_boundary_leaves_the_start_and_moves_the_end() {
    let (mut tree, div, kids) = three_children();
    let r = live(&mut tree, (div, 1), (div, 1));
    let extra = tree.create_element("b");
    tree.insert_before(div, extra, Some(kids[1])).unwrap();
    // A collapsed range stays put: offsets equal to the insert index are not "greater".
    assert_eq!(bounds(&tree, r), (div, 1, div, 1));
    let r2 = live(&mut tree, (div, 0), (div, 2));
    let more = tree.create_element("i");
    tree.append_child(div, more).unwrap();
    assert_eq!(bounds(&tree, r2), (div, 0, div, 2));
}

#[test]
fn removing_a_child_before_the_boundary_shifts_it_back() {
    let (mut tree, div, kids) = three_children();
    let r = live(&mut tree, (div, 2), (div, 3));
    tree.remove_child(div, kids[0]).unwrap();
    assert_eq!(bounds(&tree, r), (div, 1, div, 2));
}

#[test]
fn removing_the_container_moves_the_boundary_to_its_parent() {
    let (mut tree, div, kids) = three_children();
    let r = live(&mut tree, (kids[1], 0), (kids[2], 0));
    tree.remove_child(div, kids[1]).unwrap();
    assert_eq!(bounds(&tree, r), (div, 1, kids[2], 0));
}

#[test]
fn replace_data_moves_offsets_inside_and_after_the_change() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let t = tree.create_text("hello world");
    tree.append_child(root, t).unwrap();
    let r = live(&mut tree, (t, 3), (t, 9));
    tree.replace_data(t, 0, 2, "HEY").unwrap();
    assert_eq!(tree.character_data(t), Some("HEYllo world"));
    assert_eq!(bounds(&tree, r), (t, 4, t, 10));
    tree.replace_data(t, 3, 4, "").unwrap();
    assert_eq!(tree.character_data(t), Some("HEYworld"));
    assert_eq!(bounds(&tree, r), (t, 3, t, 6));
    assert_eq!(tree.replace_data(t, 99, 1, "x"), Err(DomError::IndexOutOfRange));
}

#[test]
fn replace_data_counts_characters_not_bytes() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let t = tree.create_text("añb😀c");
    tree.append_child(root, t).unwrap();
    tree.replace_data(t, 1, 1, "n").unwrap();
    tree.replace_data(t, 3, 1, "").unwrap();
    assert_eq!(tree.character_data(t), Some("anbc"));
}

#[test]
fn split_text_moves_later_boundaries_into_the_new_node() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let p = tree.create_element("p");
    tree.append_child(root, p).unwrap();
    let t = tree.create_text("abcdef");
    tree.append_child(p, t).unwrap();
    let r = live(&mut tree, (t, 1), (t, 5));
    let after = live(&mut tree, (p, 1), (p, 1));
    let tail = tree.split_text(t, 3).unwrap();
    assert_eq!(tree.character_data(t), Some("abc"));
    assert_eq!(tree.character_data(tail), Some("def"));
    assert_eq!(tree.children(p), vec![t, tail]);
    assert_eq!(bounds(&tree, r), (t, 1, tail, 2));
    // A boundary in the parent right after the split node moves past the new node.
    assert_eq!(bounds(&tree, after), (p, 2, p, 2));
    assert!(tree.split_text(t, 9).is_err());
}

#[test]
fn normalize_merges_adjacent_text_and_drops_empty_text() {
    let mut tree = DomTree::new();
    let root = tree.root_id();
    let p = tree.create_element("p");
    tree.append_child(root, p).unwrap();
    let a = tree.create_text("ab");
    let empty = tree.create_text("");
    let b = tree.create_text("cd");
    let c = tree.create_text("ef");
    for n in [a, empty, b, c] {
        tree.append_child(p, n).unwrap();
    }
    let r = live(&mut tree, (b, 1), (c, 2));
    let in_parent = live(&mut tree, (p, 3), (p, 4));
    tree.normalize(p);
    assert_eq!(tree.children(p), vec![a]);
    assert_eq!(tree.character_data(a), Some("abcdef"));
    assert_eq!(bounds(&tree, r), (a, 3, a, 6));
    assert_eq!(bounds(&tree, in_parent), (a, 4, p, 1));
}

#[test]
fn removed_ranges_stop_moving() {
    let (mut tree, div, kids) = three_children();
    let r = live(&mut tree, (div, 2), (div, 3));
    assert!(tree.live_ranges_mut().remove(r).is_some());
    tree.remove_child(div, kids[0]).unwrap();
    assert!(tree.live_ranges().get(r).is_none());
}
