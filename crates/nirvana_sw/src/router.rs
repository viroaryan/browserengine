//! Service Worker Manager & Offline Fetch Router (`ServiceWorkerManager`).
//!
//! Coordinates registration lifecycle (`register`, `update`, `unregister`, `getRegistration`,
//! `getRegistrations`), client tracking & `clients.claim()`, offline fetch interception via
//! longest-prefix scope matching, client <-> ServiceWorker messaging, and disk persistence.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nirvana_net::http::HttpHandler;
use nirvana_storage::{CachedRequest, StorageHub};
use nirvana_url::Url;
use nirvana_workers::SerializedRecord;
use nirvana_workers::worker::ScopeInit;

use crate::lifecycle::{
    ServiceWorkerRecord, ServiceWorkerState, SwClientInfo, SwRegistration, SwWorkerId, fnv1a_64,
    load_registrations, save_registrations,
};
use crate::runtime::{FetchDispatchResult, SwNetworkFetcher, SwRealm};
use crate::scope::{SwError, UpdateViaCache, match_longest_scope, resolve_and_validate_scope};

/// Script fetch result: `(source_code, optional Service-Worker-Allowed header)`.
pub type SwScriptLoader =
    Arc<dyn Fn(&str) -> Result<(String, Option<String>), String> + Send + Sync>;

/// Registration request options mirroring `navigator.serviceWorker.register(url, options)`.
#[derive(Debug, Clone, Default)]
pub struct RegisterOptions {
    pub scope: Option<String>,
    pub update_via_cache: UpdateViaCache,
    /// Optional inline script source (useful for tests or pre-fetched scripts).
    pub inline_source: Option<String>,
    pub sw_allowed_header: Option<String>,
}

/// Message delivered from a Service Worker back to a controlled window client (`client.postMessage`).
#[derive(Debug, Clone)]
pub struct ClientMessage {
    pub client_id: String,
    pub scope: String,
    pub data: SerializedRecord,
}

struct SwInner {
    root_dir: Option<PathBuf>,
    storage: StorageHub,
    registrations: BTreeMap<String, SwRegistration>,
    clients: HashMap<String, SwClientInfo>,
    client_inbox: HashMap<String, VecDeque<ClientMessage>>,
    script_loader: Option<SwScriptLoader>,
    network_fetcher: Option<SwNetworkFetcher>,
    /// Web APIs the embedder adds to every worker scope (`URL`, `TextEncoder`, ...).
    scope_init: Option<ScopeInit>,
}

/// Thread-safe Service Worker controller & offline fetch interceptor shared across tabs.
#[derive(Clone)]
pub struct ServiceWorkerManager {
    inner: Arc<Mutex<SwInner>>,
    next_worker_id: Arc<AtomicU64>,
}

impl ServiceWorkerManager {
    pub fn in_memory(storage: StorageHub) -> Self {
        Self {
            inner: Arc::new(Mutex::new(SwInner {
                root_dir: None,
                storage,
                registrations: BTreeMap::new(),
                clients: HashMap::new(),
                client_inbox: HashMap::new(),
                script_loader: None,
                network_fetcher: None,
                scope_init: None,
            })),
            next_worker_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn persistent(root_dir: impl AsRef<Path>, storage: StorageHub) -> Self {
        let dir = root_dir.as_ref().to_path_buf();
        let registrations = load_registrations(&dir);
        Self {
            inner: Arc::new(Mutex::new(SwInner {
                root_dir: Some(dir),
                storage,
                registrations,
                clients: HashMap::new(),
                client_inbox: HashMap::new(),
                script_loader: None,
                network_fetcher: None,
                scope_init: None,
            })),
            next_worker_id: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Sets a custom script loader for fetching Service Worker scripts (offline tests / custom transport).
    pub fn set_script_loader(&self, loader: SwScriptLoader) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).script_loader = Some(loader);
    }

    /// Sets a custom network fetcher used when Service Workers call `fetch(...)`.
    /// Sets what every Service Worker scope gets before its script runs: the embedder's
    /// web APIs that work off the main thread (`URL`, `TextEncoder`, `atob`, `crypto`),
    /// the same set a Dedicated Worker gets.
    pub fn set_scope_init(&self, init: ScopeInit) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).scope_init = Some(init);
    }

    fn scope_init(&self) -> Option<ScopeInit> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).scope_init.clone()
    }

    pub fn set_network_fetcher(&self, fetcher: SwNetworkFetcher) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).network_fetcher = Some(fetcher);
    }

    /// Registers a browsing-context client (tab/window) so `clients.matchAll()` and `clients.claim()` see it.
    pub fn register_client(&self, mut client: SwClientInfo) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if client.controller_scope.is_none()
            && let Some((scope, _)) = match_longest_scope(
                &client.url,
                st.registrations
                    .iter()
                    .filter(|(_, r)| r.active.as_ref().is_some_and(|w| w.state == ServiceWorkerState::Activated))
                    .map(|(s, r)| (s.as_str(), r)),
            )
        {
            client.controller_scope = Some(scope.to_string());
        }
        st.clients.insert(client.id.clone(), client);
    }

    pub fn unregister_client(&self, client_id: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.clients.remove(client_id);
        st.client_inbox.remove(client_id);
    }

    /// Returns the active controller worker record for `client_id` (or by matching `client_url`).
    pub fn controller_for(&self, client_id: &str, client_url: &str) -> Option<(String, ServiceWorkerRecord)> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = st.clients.get(client_id)
            && let Some(ref scope) = c.controller_scope
            && let Some(reg) = st.registrations.get(scope)
            && let Some(ref active) = reg.active
            && active.state == ServiceWorkerState::Activated
        {
            return Some((scope.clone(), active.clone()));
        }
        let (scope, reg) = match_longest_scope(
            client_url,
            st.registrations
                .iter()
                .filter(|(_, r)| r.active.as_ref().is_some_and(|w| w.state == ServiceWorkerState::Activated))
                .map(|(s, r)| (s.as_str(), r)),
        )?;
        Some((scope.to_string(), reg.active.clone()?))
    }

    /// Registers (or updates) a Service Worker per W3C `navigator.serviceWorker.register(url, opts)`.
    pub fn register(
        &self,
        page_url: &str,
        script_url: &str,
        opts: RegisterOptions,
    ) -> Result<SwRegistration, SwError> {
        let (script_loader, network_fetcher, storage) = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (st.script_loader.clone(), st.network_fetcher.clone(), st.storage.clone())
        };

        // Pre-validate basic origin & URL before fetching so cross-origin scripts are never fetched.
        let (_, pre_script_url, _) =
            resolve_and_validate_scope(page_url, script_url, None, None)?;

        let (source, fetched_allowed_hdr) = match opts.inline_source {
            Some(src) => (src, opts.sw_allowed_header.clone()),
            None => fetch_sw_script(&pre_script_url, &script_loader)?,
        };
        let sw_allowed = opts.sw_allowed_header.or(fetched_allowed_hdr);
        let (origin, resolved_script, scope) = resolve_and_validate_scope(
            page_url,
            script_url,
            opts.scope.as_deref(),
            sw_allowed.as_deref(),
        )?;

        // Byte-for-byte identical check against newest worker in existing registration (W3C §4.5).
        let new_hash = fnv1a_64(source.as_bytes());
        {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = st.registrations.get(&scope)
                && let Some(newest) = existing.newest_worker()
                && newest.script_url == resolved_script
                && newest.script_hash == new_hash
                && newest.script_source == source
            {
                return Ok(existing.clone());
            }
        }

        let wid = SwWorkerId(self.next_worker_id.fetch_add(1, Ordering::Relaxed));
        let mut worker_rec = ServiceWorkerRecord::new(wid, resolved_script.clone(), source.clone());
        worker_rec.state = ServiceWorkerState::Installing;

        // Boot ServiceWorkerGlobalScope and run `install` lifecycle!
        let clients_snap = self.origin_clients(&origin);
        let mut realm = SwRealm::boot_with(
            origin.clone(),
            scope.clone(),
            resolved_script.clone(),
            opts.update_via_cache,
            &source,
            storage,
            network_fetcher,
            self.scope_init(),
        )?;
        realm.set_clients(clients_snap);
        let install_eff = realm.dispatch_lifecycle("install")?;
        worker_rec.skip_waiting = install_eff.skip_waiting_called;

        let mut should_activate = false;
        {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let reg = st
                .registrations
                .entry(scope.clone())
                .or_insert_with(|| SwRegistration::new(origin.clone(), scope.clone(), opts.update_via_cache));
            reg.update_via_cache = opts.update_via_cache;
            reg.unregistered = false;
            reg.installing = Some(worker_rec);
            if reg.finish_install(true) {
                reg.begin_activate();
                should_activate = true;
            }
        }

        if should_activate {
            let activate_res = realm.dispatch_lifecycle("activate");
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match activate_res {
                Ok(act_eff) => {
                    if let Some(reg) = st.registrations.get_mut(&scope) {
                        reg.finish_activate(true);
                    }
                    if act_eff.clients_claimed {
                        for client in st.clients.values_mut() {
                            if client.origin == origin && client.url.starts_with(&scope) {
                                client.controller_scope = Some(scope.clone());
                            }
                        }
                    }
                    enqueue_client_msgs(&mut st, &scope, act_eff.client_messages);
                }
                Err(e) => {
                    if let Some(reg) = st.registrations.get_mut(&scope) {
                        reg.finish_activate(false);
                    }
                    return Err(e);
                }
            }
        }

        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        enqueue_client_msgs(&mut st, &scope, install_eff.client_messages);
        if let Some(ref root) = st.root_dir {
            save_registrations(root, &st.registrations)?;
        }
        st.registrations
            .get(&scope)
            .cloned()
            .ok_or_else(|| SwError::InvalidStateError("registration missing after install".into()))
    }

    /// Finds the longest-prefix registration matching `url` (`navigator.serviceWorker.getRegistration`).
    pub fn get_registration(&self, url: &str) -> Option<SwRegistration> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match_longest_scope(url, st.registrations.iter().map(|(s, r)| (s.as_str(), r)))
            .map(|(_, r)| r.clone())
    }

    /// Lists all registrations for `origin` (`navigator.serviceWorker.getRegistrations`).
    pub fn get_registrations(&self, origin: &str) -> Vec<SwRegistration> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.registrations
            .values()
            .filter(|r| r.origin == origin)
            .cloned()
            .collect()
    }

    /// Unregisters a Service Worker by `scope` (`registration.unregister()`).
    pub fn unregister(&self, scope: &str) -> Result<bool, SwError> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let removed = st.registrations.remove(scope).is_some();
        if removed {
            for client in st.clients.values_mut() {
                if client.controller_scope.as_deref() == Some(scope) {
                    client.controller_scope = None;
                }
            }
            if let Some(ref root) = st.root_dir {
                save_registrations(root, &st.registrations)?;
            }
        }
        Ok(removed)
    }

    /// Intercepts an outgoing HTTP fetch through the longest-prefix active Service Worker!
    /// Returns `Responded(CachedResponse)` if `event.respondWith()` handled it (offline-first!),
    /// `Passthrough` if no active SW covers `req.url` or the SW didn't call `respondWith()`,
    /// or `NetworkError` if `respondWith()` rejected.
    pub fn intercept_fetch(
        &self,
        req: &CachedRequest,
        client_id: &str,
    ) -> Result<FetchDispatchResult, SwError> {
        let (reg, active, storage, network_fetcher, clients_snap) = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let Some((_, reg)) = match_longest_scope(
                &req.url,
                st.registrations
                    .iter()
                    .filter(|(_, r)| r.active.as_ref().is_some_and(|w| w.state == ServiceWorkerState::Activated))
                    .map(|(s, r)| (s.as_str(), r)),
            ) else {
                return Ok(FetchDispatchResult::Passthrough);
            };
            let Some(active) = reg.active.clone() else {
                return Ok(FetchDispatchResult::Passthrough);
            };
            let clients_snap: Vec<SwClientInfo> = st
                .clients
                .values()
                .filter(|c| c.origin == reg.origin)
                .cloned()
                .collect();
            (reg.clone(), active, st.storage.clone(), st.network_fetcher.clone(), clients_snap)
        };

        let mut realm = SwRealm::boot_with(
            reg.origin.clone(),
            reg.scope.clone(),
            active.script_url,
            reg.update_via_cache,
            &active.script_source,
            storage,
            network_fetcher,
            self.scope_init(),
        )?;
        realm.set_clients(clients_snap);
        let (outcome, eff) = realm.dispatch_fetch(req, client_id)?;
        if !eff.client_messages.is_empty() {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            enqueue_client_msgs(&mut st, &reg.scope, eff.client_messages);
        }
        Ok(outcome)
    }

    /// Sends a structured-cloned message from a controlled client to an active Service Worker.
    pub fn post_message(
        &self,
        scope: &str,
        client_id: &str,
        data: SerializedRecord,
    ) -> Result<(), SwError> {
        let (reg, active, storage, network_fetcher, clients_snap) = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let reg = st
                .registrations
                .get(scope)
                .cloned()
                .ok_or_else(|| SwError::InvalidStateError(format!("no registration for '{scope}'")))?;
            let active = reg
                .active
                .clone()
                .ok_or_else(|| SwError::InvalidStateError("Service Worker is not active".into()))?;
            let clients_snap: Vec<SwClientInfo> = st
                .clients
                .values()
                .filter(|c| c.origin == reg.origin)
                .cloned()
                .collect();
            (reg, active, st.storage.clone(), st.network_fetcher.clone(), clients_snap)
        };

        let mut realm = SwRealm::boot_with(
            reg.origin.clone(),
            reg.scope.clone(),
            active.script_url,
            reg.update_via_cache,
            &active.script_source,
            storage,
            network_fetcher,
            self.scope_init(),
        )?;
        realm.set_clients(clients_snap);
        let eff = realm.dispatch_message(&data, client_id)?;
        if !eff.client_messages.is_empty() {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            enqueue_client_msgs(&mut st, &reg.scope, eff.client_messages);
        }
        Ok(())
    }

    /// Dispatches a `sync` or `push` event to the active Service Worker for `scope`.
    pub fn dispatch_background_event(
        &self,
        scope: &str,
        event_type: &str,
        payload: &str,
    ) -> Result<(), SwError> {
        let (reg, active, storage, network_fetcher, clients_snap) = {
            let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let reg = st
                .registrations
                .get(scope)
                .cloned()
                .ok_or_else(|| SwError::InvalidStateError(format!("no registration for '{scope}'")))?;
            let active = reg
                .active
                .clone()
                .ok_or_else(|| SwError::InvalidStateError("Service Worker is not active".into()))?;
            let clients_snap: Vec<SwClientInfo> = st
                .clients
                .values()
                .filter(|c| c.origin == reg.origin)
                .cloned()
                .collect();
            (reg, active, st.storage.clone(), st.network_fetcher.clone(), clients_snap)
        };

        let mut realm = SwRealm::boot_with(
            reg.origin.clone(),
            reg.scope.clone(),
            active.script_url,
            reg.update_via_cache,
            &active.script_source,
            storage,
            network_fetcher,
            self.scope_init(),
        )?;
        realm.set_clients(clients_snap);
        let eff = realm.dispatch_background_event(event_type, payload)?;
        if !eff.client_messages.is_empty() {
            let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            enqueue_client_msgs(&mut st, &reg.scope, eff.client_messages);
        }
        Ok(())
    }

    /// Drains all messages posted from Service Workers to `client_id` via `client.postMessage(...)`.
    pub fn drain_client_messages(&self, client_id: &str) -> Vec<ClientMessage> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.client_inbox
            .get_mut(client_id)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    fn origin_clients(&self, origin: &str) -> Vec<SwClientInfo> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.clients
            .values()
            .filter(|c| c.origin == origin)
            .cloned()
            .collect()
    }
}

fn enqueue_client_msgs(
    st: &mut SwInner,
    scope: &str,
    msgs: Vec<(String, SerializedRecord)>,
) {
    for (cid, data) in msgs {
        st.client_inbox
            .entry(cid.clone())
            .or_default()
            .push_back(ClientMessage { client_id: cid, scope: scope.to_string(), data });
    }
}

fn fetch_sw_script(
    script_url: &str,
    loader: &Option<SwScriptLoader>,
) -> Result<(String, Option<String>), SwError> {
    if let Some(custom) = loader {
        return custom(script_url).map_err(SwError::NetworkError);
    }
    let parsed = Url::parse(script_url)
        .map_err(|e| SwError::TypeError(format!("invalid script URL '{script_url}': {e}")))?;
    let http = HttpHandler::default();
    let resp = http
        .request(
            "GET",
            &parsed,
            &[("Service-Worker".into(), "script".into())],
            None,
            4 * 1024 * 1024,
        )
        .map_err(|e| SwError::NetworkError(e.to_string()))?;
    if resp.status < 200 || resp.status >= 300 {
        return Err(SwError::NetworkError(format!(
            "Service Worker script returned HTTP {}",
            resp.status
        )));
    }
    let allowed = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("service-worker-allowed"))
        .map(|(_, v)| v.clone());
    Ok((resp.decoded_text(), allowed))
}
