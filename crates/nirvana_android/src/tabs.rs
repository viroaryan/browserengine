//! Multi-tab session state: one isolated engine per tab plus cold-tab eviction.
//!
//! Every tab owns its own [`NirvanaEngine`], which means its own DOM, JavaScript
//! realm, cookie jar, Web Storage, and scroll offset. Tabs are therefore real
//! browsing contexts: selecting a tab never reloads the page it already shows.
//!
//! Two budgets keep the session inside a mobile memory envelope:
//!
//! * at most [`MAX_LIVE_ENGINES`] tabs are *live* — the rest are frozen, which
//!   serializes `{url, title, scroll, history, is_private}` and drops the engine;
//! * at most [`MAX_LIVE_FRAMEBUFFERS`] tabs hold a rasterized framebuffer, and
//!   selecting a tab releases the pixel buffer of every other tab.
//!
//! Restoring a frozen tab is deliberately split into [`TabManager::restore`]
//! (rebuild the engine and re-apply the saved scroll, cheap) and the caller's
//! deferred navigation on a background thread (re-navigate to the saved URL).
//! Private tabs are frozen to memory but never persisted beyond the session.

#![forbid(unsafe_code)]

use crate::engine::NirvanaEngine;
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::rc::Rc;

/// Maximum number of tabs whose engine (DOM + JavaScript realm) stays alive.
pub const MAX_LIVE_ENGINES: usize = 3;

/// Maximum number of tabs allowed to hold a rasterized framebuffer at once.
pub const MAX_LIVE_FRAMEBUFFERS: usize = 3;

/// Stable identifier of a tab inside a [`TabManager`].
pub type TabId = u64;

/// One entry of a tab's in-memory back/forward history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// Navigated URL.
    pub url: String,
    /// Document title captured at commit time, when known.
    pub title: Option<String>,
}

/// A browsing tab with metadata, history, and (while live) its own engine.
#[derive(Debug)]
pub struct Tab {
    /// Stable tab identifier; also used as the public engine handle.
    pub id: TabId,
    /// Live engine, or `None` while the tab is frozen and waiting for a restore.
    pub engine: Option<NirvanaEngine>,
    /// True for private tabs, which use a throwaway cookie jar.
    pub is_private: bool,
    /// Last known document title.
    pub title: String,
    /// Last known document URL.
    pub url: String,
    /// Back/forward history entries; never persisted to disk.
    pub history: Vec<HistoryEntry>,
    /// Index of the current entry inside [`Tab::history`].
    pub history_index: usize,
    /// Monotonic epoch of the last selection, used to pick the coldest tab.
    pub last_active_epoch: u64,
    /// Scroll offset captured at freeze time and re-applied after a restore.
    pub saved_scroll: (f32, f32),
    /// `Some` when a navigation commit must restore this scroll offset.
    pub pending_scroll: Option<(f32, f32)>,
    /// True while the engine was dropped and must be rebuilt before the next paint.
    pub pending_restore: bool,
}

impl Tab {
    /// Returns true when the tab currently owns a live engine.
    #[inline]
    pub fn is_live(&self) -> bool {
        self.engine.is_some()
    }

    /// Returns true when the tab must be rebuilt before it can be painted.
    #[inline]
    pub fn needs_restore(&self) -> bool {
        self.pending_restore
    }

    /// Returns true when a previous history entry can be navigated to.
    #[inline]
    pub fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    /// Returns true when a later history entry can be navigated to.
    #[inline]
    pub fn can_go_forward(&self) -> bool {
        self.history_index + 1 < self.history.len()
    }

    /// Records the engine's current document in the tab history, truncating the
    /// forward entries (classic browser back/forward behaviour).
    pub fn commit_navigation(&mut self) {
        if let Some(engine) = self.engine.as_mut() {
            if let Some(url) = engine.current_url().map(str::to_string) {
                if let Some(title) = engine.page_title().map(str::to_string) {
                    self.title = title;
                }
                self.url = url.clone();
                let title = engine.page_title().map(str::to_string);
                if self.history.get(self.history_index).map(|h| h.url.as_str()) == Some(url.as_str()) {
                    if let Some(entry) = self.history.get_mut(self.history_index) {
                        entry.title = title;
                    }
                } else {
                    self.history.truncate(self.history_index + 1);
                    self.history.push(HistoryEntry { url, title });
                    self.history_index = self.history.len() - 1;
                }
            }
            if let Some((x, y)) = self.pending_scroll.take() {
                engine.scroll_to(x, y);
            }
        }
    }
}

/// Outcome of a [`TabManager::select`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    /// False when the requested tab id does not exist.
    pub found: bool,
    /// True when the caller must rebuild and re-navigate the tab off the UI thread.
    pub needs_restore: bool,
}

/// Owns the ordered tab list, the active tab, and the per-tab engines.
#[derive(Debug)]
pub struct TabManager {
    tabs: Vec<Tab>,
    active: Option<TabId>,
    next_id: TabId,
    epoch: u64,
    viewport: (u32, u32),
    scale: f32,
    shared_cookies: Rc<RefCell<CookieJar>>,
}

impl Default for TabManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TabManager {
    /// Creates an empty manager. Tabs are added through [`TabManager::create_tab`].
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            epoch: 0,
            viewport: (1080, 1920),
            scale: 1.0,
            shared_cookies: Rc::new(RefCell::new(CookieJar::new())),
        }
    }

    /// Number of tabs in the session, frozen ones included.
    #[inline]
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// Returns true when no tab exists.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Active tab id, or `None` when the session is empty.
    #[inline]
    pub fn active_id(&self) -> Option<TabId> {
        self.active
    }

    /// Returns every tab in creation order.
    #[inline]
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// Returns the tab with `id`, if present.
    #[inline]
    pub fn tab(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    /// Returns the tab with `id` mutably, if present.
    #[inline]
    pub fn tab_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    /// Resolves a public engine handle: `0` means the active tab, anything else a tab id.
    pub fn resolve(&self, handle: u64) -> Option<&Tab> {
        if handle == 0 {
            self.active.and_then(|id| self.tab(id))
        } else {
            self.tab(handle)
        }
    }

    /// Resolves a public engine handle mutably: `0` means the active tab.
    pub fn resolve_mut(&mut self, handle: u64) -> Option<&mut Tab> {
        if handle == 0 {
            match self.active {
                Some(id) => self.tab_mut(id),
                None => None,
            }
        } else {
            self.tab_mut(handle)
        }
    }

    /// Number of tabs whose engine is currently alive.
    pub fn live_engine_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.is_live()).count()
    }

    /// Number of tabs currently holding a rasterized framebuffer.
    pub fn framebuffers_held(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| t.engine.as_ref().is_some_and(NirvanaEngine::has_framebuffer))
            .count()
    }

    /// Records the viewport size used for engines rebuilt by [`TabManager::restore`].
    pub fn set_viewport(&mut self, width: u32, height: u32) {
        self.viewport = (width.max(1), height.max(1));
    }

    /// Records the display scale applied to engines rebuilt by [`TabManager::restore`].
    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale.clamp(0.5, 10.0);
    }

    /// Creates a tab with its own engine, makes it active, and enforces the memory budget.
    ///
    /// Non-private tabs share the session cookie jar; private tabs keep a fresh,
    /// isolated jar that dies with them.
    pub fn create_tab(&mut self, is_private: bool, width: u32, height: u32) -> TabId {
        let width = width.max(1);
        let height = height.max(1);
        self.viewport = (width, height);
        self.next_id = self.next_id.max(1);
        let id = self.next_id;
        self.next_id += 1;

        let mut engine = NirvanaEngine::new(width, height);
        if !is_private {
            engine.set_cookie_jar(self.shared_cookies.clone());
        }
        engine.set_scale_factor(self.scale);

        self.epoch += 1;
        self.tabs.push(Tab {
            id,
            engine: Some(engine),
            is_private,
            title: if is_private { "Private Tab" } else { "New Tab" }.to_string(),
            url: String::new(),
            history: Vec::new(),
            history_index: 0,
            last_active_epoch: self.epoch,
            saved_scroll: (0.0, 0.0),
            pending_scroll: None,
            pending_restore: false,
        });
        self.active = Some(id);
        self.enforce_memory_policy();
        self.release_inactive_framebuffers();
        id
    }

    /// Closes a tab and returns the new active tab id, if any.
    pub fn close_tab(&mut self, id: TabId) -> Option<TabId> {
        let index = self.tabs.iter().position(|t| t.id == id)?;
        self.tabs.remove(index);
        if self.active == Some(id) {
            self.active = self.tabs.get(index).or_else(|| self.tabs.last()).map(|t| t.id);
        }
        if let Some(active) = self.active {
            self.epoch += 1;
            let epoch = self.epoch;
            let index = self.tabs.iter().position(|t| t.id == active);
            if let Some(index) = index {
                self.tabs[index].last_active_epoch = epoch;
            }
        }
        self.active
    }

    /// Closes every tab and resets the session.
    pub fn close_all(&mut self) {
        self.tabs.clear();
        self.active = None;
    }

    /// Selects a tab: updates the activity epoch, restores a usable framebuffer,
    /// and releases every other tab's framebuffer.
    pub fn select(&mut self, id: TabId) -> Selection {
        self.epoch += 1;
        let epoch = self.epoch;
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return Selection {
                found: false,
                needs_restore: false,
            };
        };
        self.active = Some(id);
        self.tabs[index].last_active_epoch = epoch;
        let needs_restore = self.tabs[index].pending_restore;
        if !needs_restore
            && let Some(engine) = self.tabs[index].engine.as_mut()
        {
            engine.ensure_framebuffer();
        }
        self.release_inactive_framebuffers();
        Selection {
            found: true,
            needs_restore,
        }
    }

    /// Releases the rasterized framebuffer of every non-active tab.
    pub fn release_inactive_framebuffers(&mut self) {
        let active = self.active;
        for tab in &mut self.tabs {
            if Some(tab.id) == active {
                continue;
            }
            if let Some(engine) = tab.engine.as_mut() {
                engine.release_framebuffer();
            }
        }
        debug_assert!(
            self.framebuffers_held() <= MAX_LIVE_FRAMEBUFFERS,
            "framebuffer budget exceeded"
        );
    }

    /// Re-renders every live tab that owns a document (used by tests and probes).
    pub fn render_all(&mut self) {
        for tab in &mut self.tabs {
            if let Some(engine) = tab.engine.as_mut() {
                engine.render();
            }
        }
    }

    /// Evicts the coldest live tab: saves `{url, title, scroll, history, is_private}`
    /// and drops its engine. The active tab is never evicted.
    pub fn freeze(&mut self, id: TabId) -> bool {
        if self.active == Some(id) {
            return false;
        }
        self.freeze_inner(id, false)
    }

    fn freeze_inner(&mut self, id: TabId, allow_active: bool) -> bool {
        if !allow_active && self.active == Some(id) {
            return false;
        }
        let Some(tab) = self.tab_mut(id) else {
            return false;
        };
        let Some(engine) = tab.engine.as_ref() else {
            return false;
        };
        tab.saved_scroll = engine.scroll_offset();
        if let Some(url) = engine.current_url().map(str::to_string) {
            tab.url = url;
        }
        if let Some(title) = engine.page_title().map(str::to_string) {
            tab.title = title;
        }
        tab.engine = None;
        tab.pending_restore = true;
        true
    }

    /// Rebuilds the engine of a frozen tab at the recorded viewport and re-applies the
    /// saved scroll. Returns the URL that still has to be re-navigated by the caller,
    /// or `None` when the tab has no page yet.
    pub fn restore(&mut self, id: TabId) -> Result<Option<String>, String> {
        let (width, height) = self.viewport;
        let scale = self.scale;
        let shared = self.shared_cookies.clone();
        let Some(tab) = self.tab_mut(id) else {
            return Err(format!("tab {id} does not exist"));
        };
        if !tab.pending_restore {
            return Ok(None);
        }
        tab.pending_restore = false;
        let mut engine = NirvanaEngine::new(width, height);
        engine.set_scale_factor(scale);
        engine.release_framebuffer();
        if !tab.is_private {
            engine.set_cookie_jar(shared);
        }
        tab.engine = Some(engine);
        let pending = tab.url.clone();
        tab.pending_scroll = if tab.saved_scroll == (0.0, 0.0) {
            None
        } else {
            Some(tab.saved_scroll)
        };
        if pending.is_empty() {
            Ok(None)
        } else {
            Ok(Some(pending))
        }
    }

    /// Applies any pending scroll restore and records the committed document in the
    /// tab history. Called after a navigation commit.
    pub fn commit_navigation(&mut self, id: TabId) {
        if let Some(tab) = self.tab_mut(id) {
            tab.commit_navigation();
        }
    }

    /// Steps the tab history one entry back. Returns true when the current entry changed.
    pub fn go_back(&mut self, id: TabId) -> bool {
        let Some(tab) = self.tab_mut(id) else {
            return false;
        };
        if !tab.can_go_back() {
            return false;
        }
        tab.history_index -= 1;
        Self::apply_history_target(tab);
        true
    }

    /// Steps the tab history one entry forward. Returns true when the current entry changed.
    pub fn go_forward(&mut self, id: TabId) -> bool {
        let Some(tab) = self.tab_mut(id) else {
            return false;
        };
        if !tab.can_go_forward() {
            return false;
        }
        tab.history_index += 1;
        Self::apply_history_target(tab);
        true
    }

    fn apply_history_target(tab: &mut Tab) {
        let Some(entry) = tab.history.get(tab.history_index).cloned() else {
            return;
        };
        tab.url = entry.url;
        if let Some(title) = entry.title {
            tab.title = title;
        }
        if let Some(engine) = tab.engine.as_mut() {
            let _ = engine.navigate(&tab.url);
        }
    }

    /// Flips a tab between shared and private cookie isolation.
    ///
    /// Live tabs are frozen when a page is already loaded so the next render uses a
    /// JavaScript realm bound to the new jar; the caller is told to schedule a
    /// deferred restore-navigation.
    pub fn set_private(&mut self, id: TabId, is_private: bool) -> bool {
        let shared = self.shared_cookies.clone();
        let Some(tab) = self.tab_mut(id) else {
            return false;
        };
        if tab.is_private == is_private {
            return false;
        }
        tab.is_private = is_private;
        let new_jar = if is_private {
            Rc::new(RefCell::new(CookieJar::new()))
        } else {
            shared
        };
        if let Some(engine) = tab.engine.as_mut() {
            engine.set_cookie_jar(new_jar);
        }
        if tab.url.is_empty() {
            return false;
        }
        self.freeze_inner(id, true)
    }

    /// Clears cookies, Web Storage, and the image cache of a tab.
    ///
    /// Private tabs clear their throwaway jar; shared tabs clear the session jar
    /// used by every non-private tab.
    pub fn clear_data(&mut self, id: TabId) -> bool {
        let shared = self.shared_cookies.clone();
        let Some(tab) = self.tab_mut(id) else {
            return false;
        };
        if let Some(engine) = tab.engine.as_mut() {
            if tab.is_private {
                engine.clear_cookies();
            }
            engine.clear_storage();
            engine.clear_image_cache();
        }
        if !tab.is_private {
            shared.borrow_mut().clear();
        }
        true
    }

    /// Serializes the session to the JSON shape consumed by the Android tab switcher.
    pub fn list_json(&self) -> String {
        let mut out = String::with_capacity(32 + self.tabs.len() * 128);
        out.push_str("{\"active\":");
        out.push_str(&self.active.unwrap_or(0).to_string());
        out.push_str(",\"maxLive\":");
        out.push_str(&MAX_LIVE_ENGINES.to_string());
        out.push_str(",\"tabs\":[");
        for (i, tab) in self.tabs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                concat!(
                    "{{\"id\":{},\"title\":\"{}\",\"url\":\"{}\",\"isPrivate\":{},",
                    "\"isActive\":{},\"live\":{},\"needsRestore\":{},",
                    "\"canGoBack\":{},\"canGoForward\":{},\"historyLength\":{}}}"
                ),
                tab.id,
                json_escape(&tab.title),
                json_escape(&tab.url),
                tab.is_private,
                self.active == Some(tab.id),
                tab.is_live(),
                tab.pending_restore,
                tab.can_go_back(),
                tab.can_go_forward(),
                tab.history.len(),
            ));
        }
        out.push_str("]}");
        out
    }

    /// Count of tabs whose engine is alive or frozen by the budget.
    pub fn frozen_count(&self) -> usize {
        self.tabs.iter().filter(|t| t.needs_restore()).count()
    }

    fn enforce_memory_policy(&mut self) {
        while self.live_engine_count() > MAX_LIVE_ENGINES {
            let Some(victim) = self.coldest_victim() else {
                break;
            };
            if !self.freeze(victim) {
                break;
            }
        }
    }

    fn coldest_victim(&self) -> Option<TabId> {
        self.tabs
            .iter()
            .filter(|t| t.is_live() && Some(t.id) != self.active)
            .min_by_key(|t| t.last_active_epoch)
            .map(|t| t.id)
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}
