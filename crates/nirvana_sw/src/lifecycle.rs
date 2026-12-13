//! W3C Service Worker Lifecycle State Machine, Client Registry, and Persistent Registration Store.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use nirvana_storage::wal::{BinReader, BinWriter, read_verified_snapshot, write_atomic_snapshot};

use crate::scope::{NavigationPreloadState, SwError, UpdateViaCache};

/// W3C `ServiceWorkerState` (§3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceWorkerState {
    Parsed,
    Installing,
    Installed,
    Activating,
    Activated,
    Redundant,
}

impl ServiceWorkerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parsed => "parsed",
            Self::Installing => "installing",
            Self::Installed => "installed",
            Self::Activating => "activating",
            Self::Activated => "activated",
            Self::Redundant => "redundant",
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Parsed,
            1 => Self::Installing,
            2 => Self::Installed,
            3 => Self::Activating,
            4 => Self::Activated,
            _ => Self::Redundant,
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::Parsed => 0,
            Self::Installing => 1,
            Self::Installed => 2,
            Self::Activating => 3,
            Self::Activated => 4,
            Self::Redundant => 5,
        }
    }
}

/// Unique identifier for a Service Worker instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SwWorkerId(pub u64);

/// Descriptor of a single Service Worker version inside a registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceWorkerRecord {
    pub id: SwWorkerId,
    pub script_url: String,
    pub script_source: String,
    pub script_hash: u64,
    pub state: ServiceWorkerState,
    pub skip_waiting: bool,
}

impl ServiceWorkerRecord {
    pub fn new(id: SwWorkerId, script_url: String, script_source: String) -> Self {
        let script_hash = fnv1a_64(script_source.as_bytes());
        Self {
            id,
            script_url,
            script_source,
            script_hash,
            state: ServiceWorkerState::Parsed,
            skip_waiting: false,
        }
    }
}

/// W3C `ServiceWorkerRegistration` record persisted per `(origin, scope)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwRegistration {
    pub origin: String,
    pub scope: String,
    pub update_via_cache: UpdateViaCache,
    pub navigation_preload: NavigationPreloadState,
    pub installing: Option<ServiceWorkerRecord>,
    pub waiting: Option<ServiceWorkerRecord>,
    pub active: Option<ServiceWorkerRecord>,
    pub unregistered: bool,
}

impl SwRegistration {
    pub fn new(origin: String, scope: String, update_via_cache: UpdateViaCache) -> Self {
        Self {
            origin,
            scope,
            update_via_cache,
            navigation_preload: NavigationPreloadState::default(),
            installing: None,
            waiting: None,
            active: None,
            unregistered: false,
        }
    }

    /// Returns the newest worker (`installing` -> `waiting` -> `active`) per W3C §4.3.
    pub fn newest_worker(&self) -> Option<&ServiceWorkerRecord> {
        self.installing
            .as_ref()
            .or(self.waiting.as_ref())
            .or(self.active.as_ref())
    }

    /// Transitions an installing worker to `Installed` (`waiting`) and returns whether
    /// it can immediately promote to `Activating` (either `skipWaiting()` was called or
    /// there is no existing `active` worker).
    pub fn finish_install(&mut self, succeeded: bool) -> bool {
        let Some(mut worker) = self.installing.take() else {
            return false;
        };
        if !succeeded {
            worker.state = ServiceWorkerState::Redundant;
            return false;
        }
        worker.state = ServiceWorkerState::Installed;
        let can_activate_now = worker.skip_waiting || self.active.is_none();
        if let Some(mut old_waiting) = self.waiting.replace(worker) {
            old_waiting.state = ServiceWorkerState::Redundant;
        }
        can_activate_now
    }

    /// Moves `waiting` -> `active` in `Activating` state, marking any prior `active` as `Redundant`.
    pub fn begin_activate(&mut self) -> Option<&ServiceWorkerRecord> {
        let mut next = self.waiting.take()?;
        if let Some(mut old_active) = self.active.take() {
            old_active.state = ServiceWorkerState::Redundant;
        }
        next.state = ServiceWorkerState::Activating;
        self.active = Some(next);
        self.active.as_ref()
    }

    /// Completes activation (`Activating` -> `Activated`).
    pub fn finish_activate(&mut self, succeeded: bool) {
        if let Some(ref mut w) = self.active {
            w.state = if succeeded {
                ServiceWorkerState::Activated
            } else {
                ServiceWorkerState::Redundant
            };
        }
        if !succeeded {
            self.active = None;
        }
    }
}

/// Metadata for a controlled window/worker client exposed via `self.clients.matchAll()` / `get(id)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwClientInfo {
    pub id: String,
    pub url: String,
    pub origin: String,
    pub client_type: String,
    pub visibility_state: String,
    pub focused: bool,
    pub controller_scope: Option<String>,
}

impl SwClientInfo {
    pub fn window(id: impl Into<String>, url: impl Into<String>, origin: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            url: url.into(),
            origin: origin.into(),
            client_type: "window".into(),
            visibility_state: "visible".into(),
            focused: true,
            controller_scope: None,
        }
    }
}

/// 64-bit FNV-1a hash for byte-for-byte Service Worker update detection.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Serializes and persists all registrations to `root_dir/sw/registrations.nsdb`.
pub fn save_registrations(
    root_dir: &Path,
    regs: &BTreeMap<String, SwRegistration>,
) -> Result<(), SwError> {
    let mut w = BinWriter::new();
    w.u32(regs.len() as u32);
    for reg in regs.values() {
        w.str(&reg.origin);
        w.str(&reg.scope);
        w.str(reg.update_via_cache.as_str());
        w.bool(reg.navigation_preload.enabled);
        w.str(&reg.navigation_preload.header_value);
        encode_opt_worker(&mut w, reg.active.as_ref());
        encode_opt_worker(&mut w, reg.waiting.as_ref());
    }
    let path = registrations_path(root_dir);
    write_atomic_snapshot(&path, &w.buf).map_err(|e| SwError::InvalidStateError(e.to_string()))
}

/// Loads persisted registrations from `root_dir/sw/registrations.nsdb`.
pub fn load_registrations(root_dir: &Path) -> BTreeMap<String, SwRegistration> {
    let path = registrations_path(root_dir);
    let Ok(Some(bytes)) = read_verified_snapshot(&path) else {
        return BTreeMap::new();
    };
    decode_registrations(&bytes).unwrap_or_default()
}

fn registrations_path(root_dir: &Path) -> PathBuf {
    root_dir.join("sw").join("registrations.nsdb")
}

fn encode_opt_worker(w: &mut BinWriter, rec: Option<&ServiceWorkerRecord>) {
    match rec {
        Some(r) => {
            w.bool(true);
            w.u64(r.id.0);
            w.str(&r.script_url);
            w.str(&r.script_source);
            w.u64(r.script_hash);
            w.u8(r.state.to_u8());
            w.bool(r.skip_waiting);
        }
        None => w.bool(false),
    }
}

fn decode_opt_worker(r: &mut BinReader<'_>) -> Result<Option<ServiceWorkerRecord>, SwError> {
    if !r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))? {
        return Ok(None);
    }
    let id = SwWorkerId(r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?);
    let script_url = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
    let script_source = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
    let script_hash = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
    let state = ServiceWorkerState::from_u8(
        r.u8().map_err(|e| SwError::InvalidStateError(e.to_string()))?,
    );
    let skip_waiting = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
    Ok(Some(ServiceWorkerRecord {
        id,
        script_url,
        script_source,
        script_hash,
        state,
        skip_waiting,
    }))
}

fn decode_registrations(bytes: &[u8]) -> Result<BTreeMap<String, SwRegistration>, SwError> {
    let mut r = BinReader::new(bytes);
    let count = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let origin = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
        let scope = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
        let uvc_s = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
        let update_via_cache = UpdateViaCache::parse(&uvc_s).unwrap_or_default();
        let np_enabled = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
        let np_hdr = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
        let active = decode_opt_worker(&mut r)?;
        let waiting = decode_opt_worker(&mut r)?;
        out.insert(
            scope.clone(),
            SwRegistration {
                origin,
                scope,
                update_via_cache,
                navigation_preload: NavigationPreloadState {
                    enabled: np_enabled,
                    header_value: np_hdr,
                },
                installing: None,
                waiting,
                active,
                unregistered: false,
            },
        );
    }
    Ok(out)
}
