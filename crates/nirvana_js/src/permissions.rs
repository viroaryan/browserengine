//! Site permissions (notifications) and web notifications.
//!
//! * [`SitePermissions`] remembers, per origin, what the user allowed or blocked. Every
//!   normal tab of a profile shares one, and it can be saved to disk.
//! * [`PageRequests`] is one tab's outbox: permission prompts the page asked for and
//!   notifications it wants shown. The app drains it, shows the prompt or the system
//!   notification, and reports the answer or a click back to the page.
//!
//! A page can ask for a permission at most once per page load, so a site cannot loop on
//! prompts, and a permission the user blocked is never asked for again.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use priti12::{Value, Vm};

use crate::host::{arg, arg_str, global_set, host_fn, js_str, to_str};

/// Permission kinds a page can ask for.
pub const KNOWN_PERMISSIONS: &[&str] = &["notifications"];

/// What the user decided for an origin and permission kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionState {
    /// Not asked yet (`"default"`; `"prompt"` in the Permissions API).
    Default,
    /// Allowed.
    Granted,
    /// Blocked.
    Denied,
}

impl PermissionState {
    /// The value `Notification.permission` reports.
    pub fn as_str(self) -> &'static str {
        match self {
            PermissionState::Default => "default",
            PermissionState::Granted => "granted",
            PermissionState::Denied => "denied",
        }
    }
}

const PERMISSIONS_HEADER: &str = "NIRVANA-PERMISSIONS 1";

/// Per-origin permission decisions.
#[derive(Debug, Default, Clone)]
pub struct SitePermissions {
    decisions: HashMap<(String, String), bool>,
    deny_all: bool,
    version: u64,
}

impl SitePermissions {
    /// Creates an empty store where nothing has been decided.
    pub fn new() -> Self {
        Self::default()
    }

    /// A store that blocks everything without asking (used by private tabs).
    pub fn deny_all() -> Self {
        Self {
            deny_all: true,
            ..Self::default()
        }
    }

    /// Bumped on every change; lets callers skip writing an unchanged store to disk.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The decision for `origin` and `kind`.
    pub fn get(&self, origin: &str, kind: &str) -> PermissionState {
        if self.deny_all || !is_secure_origin(origin) || !KNOWN_PERMISSIONS.contains(&kind) {
            return PermissionState::Denied;
        }
        match self.decisions.get(&(origin.to_string(), kind.to_string())) {
            Some(true) => PermissionState::Granted,
            Some(false) => PermissionState::Denied,
            None => PermissionState::Default,
        }
    }

    /// Records the user's decision. `None` forgets it, so the site may ask again.
    pub fn set(&mut self, origin: &str, kind: &str, granted: Option<bool>) {
        if self.deny_all || !KNOWN_PERMISSIONS.contains(&kind) || origin.is_empty() {
            return;
        }
        let key = (origin.to_string(), kind.to_string());
        let changed = match granted {
            Some(g) => self.decisions.insert(key, g) != Some(g),
            None => self.decisions.remove(&key).is_some(),
        };
        if changed {
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Every decision as `(origin, kind, granted)`, sorted, for a site-settings screen.
    pub fn list(&self) -> Vec<(String, String, bool)> {
        let mut out: Vec<_> = self
            .decisions
            .iter()
            .map(|((o, k), g)| (o.clone(), k.clone(), *g))
            .collect();
        out.sort();
        out
    }

    /// Forgets every decision.
    pub fn clear(&mut self) {
        if !self.decisions.is_empty() {
            self.decisions.clear();
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Serializes decisions as `origin<TAB>kind<TAB>allow|block` lines.
    pub fn to_persistent_string(&self) -> String {
        let mut out = String::from(PERMISSIONS_HEADER);
        out.push('\n');
        for (origin, kind, granted) in self.list() {
            if origin.contains(['\t', '\n', '\r']) {
                continue;
            }
            out.push_str(&origin);
            out.push('\t');
            out.push_str(&kind);
            out.push('\t');
            out.push_str(if granted { "allow" } else { "block" });
            out.push('\n');
        }
        out
    }

    /// Loads decisions written by [`SitePermissions::to_persistent_string`]. Returns how
    /// many were loaded; unknown kinds and malformed lines are skipped.
    pub fn load_persistent_str(&mut self, data: &str) -> usize {
        let mut lines = data.lines();
        if lines.next() != Some(PERMISSIONS_HEADER) {
            return 0;
        }
        let mut loaded = 0;
        for line in lines {
            let mut parts = line.split('\t');
            let (Some(origin), Some(kind), Some(value), None) = (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let granted = match value {
                "allow" => true,
                "block" => false,
                _ => continue,
            };
            if origin.is_empty() || !KNOWN_PERMISSIONS.contains(&kind) {
                continue;
            }
            self.decisions.insert((origin.to_string(), kind.to_string()), granted);
            loaded += 1;
        }
        if loaded > 0 {
            self.version = self.version.wrapping_add(1);
        }
        loaded
    }
}

/// Permissions need a secure context: https, or a local development host.
pub fn is_secure_origin(origin: &str) -> bool {
    if origin.starts_with("https://") {
        return true;
    }
    let Some(rest) = origin.strip_prefix("http://") else {
        return false;
    };
    let host = rest.rsplit_once(':').map_or(rest, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) { h } else { rest }
    });
    host == "localhost" || host.ends_with(".localhost") || host == "127.0.0.1" || host == "[::1]"
}

/// A notification a page asked to show.
#[derive(Debug, Clone, PartialEq)]
pub struct WebNotification {
    /// Id the page knows it by; clicks and closes are reported with it.
    pub id: u64,
    /// Origin that created it.
    pub origin: String,
    /// Title line.
    pub title: String,
    /// Body text.
    pub body: String,
    /// Icon URL, already resolved against the page, or empty.
    pub icon: String,
    /// Tag: a new notification with the same tag replaces the old one.
    pub tag: String,
    /// True when the page asked for no sound or vibration.
    pub silent: bool,
}

/// Longest title or body kept for a system notification.
const MAX_NOTIFICATION_TEXT: usize = 1000;

/// Most notifications one page may show per page load (spam guard).
pub const MAX_NOTIFICATIONS_PER_PAGE: usize = 50;

/// One tab's outbox of prompts and notifications.
#[derive(Debug, Default)]
pub struct PageRequests {
    prompts: Vec<(String, String)>,
    asked: HashSet<(String, String)>,
    notifications: Vec<WebNotification>,
    closed: Vec<u64>,
    shown_this_page: usize,
    next_id: u64,
}

impl PageRequests {
    /// Creates an empty outbox.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new page: the page may ask for each permission once more.
    pub fn new_page(&mut self) {
        self.asked.clear();
        self.prompts.clear();
        self.shown_this_page = 0;
    }

    /// True when nothing is waiting for the app.
    pub fn is_empty(&self) -> bool {
        self.prompts.is_empty() && self.notifications.is_empty() && self.closed.is_empty()
    }

    /// Takes the permission prompts waiting to be shown, as `(origin, kind)`.
    pub fn take_prompts(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.prompts)
    }

    /// Takes the notifications waiting to be shown.
    pub fn take_notifications(&mut self) -> Vec<WebNotification> {
        std::mem::take(&mut self.notifications)
    }

    /// Takes the ids of notifications the page closed itself.
    pub fn take_closed(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.closed)
    }

    /// The prompt is queued only the first time this page asks.
    fn request(&mut self, origin: &str, kind: &str) {
        let key = (origin.to_string(), kind.to_string());
        if self.asked.insert(key.clone()) {
            self.prompts.push(key);
        }
    }

    fn notify(&mut self, mut n: WebNotification) -> u64 {
        if self.shown_this_page >= MAX_NOTIFICATIONS_PER_PAGE {
            return 0;
        }
        self.shown_this_page += 1;
        self.next_id += 1;
        n.id = self.next_id;
        if !n.tag.is_empty() {
            self.notifications.retain(|old| old.tag != n.tag || old.origin != n.origin);
        }
        self.notifications.push(n);
        self.next_id
    }

    fn close(&mut self, id: u64) {
        let before = self.notifications.len();
        self.notifications.retain(|n| n.id != id);
        if self.notifications.len() == before {
            self.closed.push(id);
        }
    }
}

/// The two stores one realm talks to; swapped by the engine when a tab joins a profile.
#[derive(Debug, Clone)]
pub struct PermissionHost {
    /// Decisions (shared by a profile's normal tabs).
    pub store: Rc<RefCell<SitePermissions>>,
    /// This tab's outbox.
    pub outbox: Rc<RefCell<PageRequests>>,
}

impl Default for PermissionHost {
    fn default() -> Self {
        Self {
            store: Rc::new(RefCell::new(SitePermissions::new())),
            outbox: Rc::new(RefCell::new(PageRequests::new())),
        }
    }
}

fn clip(s: String) -> String {
    if s.len() <= MAX_NOTIFICATION_TEXT {
        return s;
    }
    let mut end = MAX_NOTIFICATION_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// Installs the host functions the prelude's `Notification` and `navigator.permissions`
/// are built on.
pub(crate) fn install(
    vm: &mut Vm,
    host: Rc<RefCell<PermissionHost>>,
    origin: Rc<RefCell<String>>,
    url: Rc<RefCell<String>>,
) {
    let (h, o) = (host.clone(), origin.clone());
    let f = host_fn(vm, "__nirvanaPermState", 1, move |vm, _this, args, _| {
        let kind = arg_str(vm, args, 0)?;
        let state = h.borrow().store.borrow().get(&o.borrow(), &kind);
        Ok(js_str(state.as_str()))
    });
    global_set(vm, "__nirvanaPermState", Value::Object(f));

    let (h, o) = (host.clone(), origin.clone());
    let f = host_fn(vm, "__nirvanaPermRequest", 1, move |vm, _this, args, _| {
        let kind = arg_str(vm, args, 0)?;
        let origin = o.borrow().clone();
        let host = h.borrow();
        let state = host.store.borrow().get(&origin, &kind);
        if state == PermissionState::Default {
            host.outbox.borrow_mut().request(&origin, &kind);
        }
        Ok(js_str(state.as_str()))
    });
    global_set(vm, "__nirvanaPermRequest", Value::Object(f));

    let (h, o) = (host.clone(), origin);
    let f = host_fn(vm, "__nirvanaNotify", 5, move |vm, _this, args, _| {
        let title = clip(arg_str(vm, args, 0)?);
        let body_v = arg(args, 1);
        let body = if body_v.is_nullish() { String::new() } else { clip(to_str(vm, &body_v)?) };
        let icon_v = arg(args, 2);
        let icon_raw = if icon_v.is_nullish() { String::new() } else { to_str(vm, &icon_v)? };
        let tag_v = arg(args, 3);
        let tag = if tag_v.is_nullish() { String::new() } else { to_str(vm, &tag_v)? };
        let silent = matches!(arg(args, 4), Value::Bool(true));
        let origin = o.borrow().clone();
        let host = h.borrow();
        if host.store.borrow().get(&origin, "notifications") != PermissionState::Granted {
            return Ok(Value::Number(0.0));
        }
        let icon = if icon_raw.is_empty() {
            String::new()
        } else {
            nirvana_url::Url::parse(&url.borrow())
                .ok()
                .and_then(|base| base.join(&icon_raw).ok())
                .map(|u| u.as_str().to_string())
                .filter(|u| u.starts_with("https://") || u.starts_with("http://") || u.starts_with("data:image/"))
                .unwrap_or_default()
        };
        let id = host.outbox.borrow_mut().notify(WebNotification {
            id: 0,
            origin,
            title,
            body,
            icon,
            tag,
            silent,
        });
        Ok(Value::Number(id as f64))
    });
    global_set(vm, "__nirvanaNotify", Value::Object(f));

    let h = host;
    let f = host_fn(vm, "__nirvanaNotifyClose", 1, move |vm, _this, args, _| {
        let id = vm.to_number(&arg(args, 0))?;
        if id >= 1.0 {
            h.borrow().outbox.borrow_mut().close(id as u64);
        }
        Ok(Value::Undefined)
    });
    global_set(vm, "__nirvanaNotifyClose", Value::Object(f));
}
