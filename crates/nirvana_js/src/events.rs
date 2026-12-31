//! DOM EventTarget listener registry supporting capture, bubble, `once`,
//! `removeEventListener`, and `Window` / `Document` / `Node` targets.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nirvana_dom::NodeId;
use priti12::ObjRef;

/// Identifies any DOM `EventTarget` in the realm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventTargetId {
    Window,
    Document,
    Node(NodeId),
}

/// One registered event listener entry.
#[derive(Clone)]
pub struct EventListenerEntry {
    pub callback: ObjRef,
    pub capture: bool,
    pub once: bool,
}

/// Listeners by event target and event type.
pub type ListenerMap = HashMap<(EventTargetId, String), Vec<EventListenerEntry>>;
#[derive(Default, Clone)]
pub struct EventRegistry {
    pub listeners: Rc<RefCell<ListenerMap>>,
}

impl EventRegistry {
    pub fn new() -> Self {
        Self {
            listeners: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// Whether any target has a listener for one of `types` (lower case).
    pub fn listens_for_any(&self, types: &[&str]) -> bool {
        self.listeners.borrow().iter().any(|((_, t), list)| !list.is_empty() && types.contains(&t.as_str()))
    }

    /// Registers a bubble-phase listener on a DOM node (backwards-compatible helper).
    pub fn add_listener(&self, node_id: NodeId, event_type: &str, callback: ObjRef) {
        self.add_target_listener(EventTargetId::Node(node_id), event_type, callback, false, false);
    }

    /// Registers a listener on any `EventTargetId` with capture and `once` flags.
    pub fn add_target_listener(
        &self,
        target: EventTargetId,
        event_type: &str,
        callback: ObjRef,
        capture: bool,
        once: bool,
    ) {
        let mut map = self.listeners.borrow_mut();
        let key = (target, event_type.to_ascii_lowercase());
        let list = map.entry(key).or_default();
        // Per DOM spec §2.7: ignore duplicate (callback, capture) pairs on the same target/type.
        if list
            .iter()
            .any(|e| e.capture == capture && e.callback == callback)
        {
            return;
        }
        list.push(EventListenerEntry {
            callback,
            capture,
            once,
        });
    }

    /// Removes a previously registered listener matching `(target, event_type, callback, capture)`.
    pub fn remove_target_listener(
        &self,
        target: EventTargetId,
        event_type: &str,
        callback: ObjRef,
        capture: bool,
    ) {
        let mut map = self.listeners.borrow_mut();
        let key = (target, event_type.to_ascii_lowercase());
        if let Some(list) = map.get_mut(&key) {
            list.retain(|e| !(e.capture == capture && e.callback == callback));
            if list.is_empty() {
                map.remove(&key);
            }
        }
    }

    /// Returns all listeners registered on a node (legacy helper).
    pub fn get_listeners(&self, node_id: NodeId, event_type: &str) -> Vec<ObjRef> {
        self.listeners
            .borrow()
            .get(&(EventTargetId::Node(node_id), event_type.to_ascii_lowercase()))
            .map(|list| list.iter().map(|e| e.callback).collect())
            .unwrap_or_default()
    }

    /// Returns listeners matching `target`, `event_type`, and `capture` phase, removing any `once` entries.
    pub fn take_phase_listeners(
        &self,
        target: EventTargetId,
        event_type: &str,
        capture: Option<bool>,
    ) -> Vec<ObjRef> {
        let mut map = self.listeners.borrow_mut();
        let key = (target, event_type.to_ascii_lowercase());
        let Some(list) = map.get_mut(&key) else {
            return Vec::new();
        };
        let mut matched = Vec::new();
        let mut remaining = Vec::with_capacity(list.len());
        for entry in list.drain(..) {
            let phase_ok = match capture {
                Some(want) => entry.capture == want,
                None => true,
            };
            if phase_ok {
                matched.push(entry.callback);
                if !entry.once {
                    remaining.push(entry);
                }
            } else {
                remaining.push(entry);
            }
        }
        if remaining.is_empty() {
            map.remove(&key);
        } else {
            *list = remaining;
        }
        matched
    }

    /// Every registered callback, for the GC root set.
    pub fn roots(&self, out: &mut Vec<ObjRef>) {
        for list in self.listeners.borrow().values() {
            out.extend(list.iter().map(|e| e.callback));
        }
    }

    pub fn clear(&self) {
        self.listeners.borrow_mut().clear();
    }
}
