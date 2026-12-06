//! DOM EventTarget listener registry supporting capture, bubble, `once`,
//! `removeEventListener`, and `Window` / `Document` / `Node` targets.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use boa_engine::JsObject;
use boa_gc::{Finalize, Trace};
use nirvana_dom::NodeId;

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
    pub callback: JsObject,
    pub capture: bool,
    pub once: bool,
}

#[derive(Default, Clone, Trace, Finalize)]
pub struct EventRegistry {
    #[unsafe_ignore_trace]
    pub listeners: Rc<RefCell<HashMap<(EventTargetId, String), Vec<EventListenerEntry>>>>,
}

impl EventRegistry {
    pub fn new() -> Self {
        Self {
            listeners: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// Registers a bubble-phase listener on a DOM node (backwards-compatible helper).
    pub fn add_listener(&self, node_id: NodeId, event_type: &str, callback: JsObject) {
        self.add_target_listener(EventTargetId::Node(node_id), event_type, callback, false, false);
    }

    /// Registers a listener on any `EventTargetId` with capture and `once` flags.
    pub fn add_target_listener(
        &self,
        target: EventTargetId,
        event_type: &str,
        callback: JsObject,
        capture: bool,
        once: bool,
    ) {
        let mut map = self.listeners.borrow_mut();
        let key = (target, event_type.to_ascii_lowercase());
        let list = map.entry(key).or_default();
        // Per DOM spec §2.7: ignore duplicate (callback, capture) pairs on the same target/type.
        if list
            .iter()
            .any(|e| e.capture == capture && JsObject::equals(&e.callback, &callback))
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
        callback: &JsObject,
        capture: bool,
    ) {
        let mut map = self.listeners.borrow_mut();
        let key = (target, event_type.to_ascii_lowercase());
        if let Some(list) = map.get_mut(&key) {
            list.retain(|e| !(e.capture == capture && JsObject::equals(&e.callback, callback)));
            if list.is_empty() {
                map.remove(&key);
            }
        }
    }

    /// Returns all listeners registered on a node (legacy helper).
    pub fn get_listeners(&self, node_id: NodeId, event_type: &str) -> Vec<JsObject> {
        self.listeners
            .borrow()
            .get(&(EventTargetId::Node(node_id), event_type.to_ascii_lowercase()))
            .map(|list| list.iter().map(|e| e.callback.clone()).collect())
            .unwrap_or_default()
    }

    /// Returns listeners matching `target`, `event_type`, and `capture` phase, removing any `once` entries.
    pub fn take_phase_listeners(
        &self,
        target: EventTargetId,
        event_type: &str,
        capture: Option<bool>,
    ) -> Vec<JsObject> {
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
                matched.push(entry.callback.clone());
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

    pub fn clear(&self) {
        self.listeners.borrow_mut().clear();
    }
}
