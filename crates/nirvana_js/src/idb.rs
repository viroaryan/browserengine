//! Main-thread JS Web API bindings for `nirvana_storage`:
//! - `globalThis.indexedDB` (`open`, `deleteDatabase`, `databases`, `cmp`)
//! - `globalThis.IDBKeyRange` (`only`, `lowerBound`, `upperBound`, `bound`, `includes`)
//! - `IDBDatabase`, `IDBTransaction`, `IDBObjectStore`, `IDBIndex`, `IDBCursor`
//! - `globalThis.caches` (`CacheStorage` & `Cache` with `ignoreSearch`/`ignoreMethod`/`ignoreVary`)
//! - `navigator.storage` (`estimate`, `persist`, `persisted`, `getDirectory` OPFS)
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use nirvana_storage::{
    CacheQueryOptions, CachedRequest, CachedResponse, CursorDirection, IdbCursor, IdbKey,
    IdbKeyRange, IndexOptions, KeyPath, ObjectStoreOptions, StorageError, StorageHub,
    TransactionMode, TxId,
};
use nirvana_workers::{structured_deserialize, structured_serialize};
use priti12::{Value, Vm};

/// Per-realm handle to the shared `StorageHub` plus live JS cursor table.
#[derive(Clone)]
pub struct StorageHostState {
    pub hub: StorageHub,
    current_origin: Rc<RefCell<String>>,
    current_url: Rc<RefCell<String>>,
    cursors: Rc<RefCell<HashMap<u64, IdbCursor>>>,
    next_cursor: Rc<RefCell<u64>>,
}

impl StorageHostState {
    pub fn new(
        hub: StorageHub,
        current_origin: Rc<RefCell<String>>,
        current_url: Rc<RefCell<String>>,
    ) -> Self {
        Self {
            hub,
            current_origin,
            current_url,
            cursors: Rc::new(RefCell::new(HashMap::new())),
            next_cursor: Rc::new(RefCell::new(1)),
        }
    }

    fn origin(&self) -> String {
        self.current_origin.borrow().clone()
    }

    fn resolve_url(&self, raw: &str) -> String {
        let base_str = self.current_url.borrow().clone();
        if let Ok(base) = nirvana_url::Url::parse(&base_str)
            && let Ok(u) = base.join(raw)
        {
            return u.as_str();
        }
        raw.to_string()
    }
}

fn storage_err(vm: &mut Vm, e: StorageError) -> Value {
    vm.type_error(&format!("{}: {}", e.dom_name(), e.message()))
}

fn js_to_idb_key(vm: &mut Vm, val: &Value) -> Result<IdbKey, StorageError> {
    let rec = structured_serialize(vm, val, &[])
        .map_err(|e| StorageError::DataError(e.0))?;
    IdbKey::from_serialized(&rec)
}

fn idb_key_to_js(vm: &mut Vm, key: &IdbKey) -> Result<Value, Value> {
    let rec = key.to_serialized_record();
    structured_deserialize(vm, &rec).map_err(|e| vm.type_error(&e.0))
}

fn js_to_key_range(vm: &mut Vm, val: &Value) -> Result<IdbKeyRange, StorageError> {
    if val.is_nullish() {
        return Ok(IdbKeyRange::all());
    }
    if val.as_object().is_some()
        && let Ok(Value::Bool(true)) = vm.get(val, "__nirvanaKeyRange")
    {
        let lower_v = vm.get(val, "lower").unwrap_or(Value::Undefined);
        let upper_v = vm.get(val, "upper").unwrap_or(Value::Undefined);
        let lower_open = vm
            .get(val, "lowerOpen")
            .ok()
            .and_then(|v| if let Value::Bool(b) = v { Some(b) } else { None })
            .unwrap_or(false);
        let upper_open = vm
            .get(val, "upperOpen")
            .ok()
            .and_then(|v| if let Value::Bool(b) = v { Some(b) } else { None })
            .unwrap_or(false);
        let lower = if lower_v.is_nullish() { None } else { Some(js_to_idb_key(vm, &lower_v)?) };
        let upper = if upper_v.is_nullish() { None } else { Some(js_to_idb_key(vm, &upper_v)?) };
        return Ok(IdbKeyRange { lower, upper, lower_open, upper_open });
    }
    Ok(IdbKeyRange::only(js_to_idb_key(vm, val)?))
}

/// A key path as script sees it: `null`, a string, or an array of strings.
fn key_path_value(vm: &mut Vm, kp: Option<&KeyPath>) -> Value {
    match kp {
        None => Value::Null,
        Some(KeyPath::Single(s)) => Value::str(s),
        Some(KeyPath::Multi(v)) => {
            let items = v.iter().map(|s| Value::str(s)).collect();
            vm.new_array(items)
        }
    }
}

fn js_to_key_path(vm: &mut Vm, val: &Value) -> Result<Option<KeyPath>, StorageError> {
    if val.is_nullish() {
        return Ok(None);
    }
    if val.as_object().is_some()
        && let Ok(len_v) = vm.get(val, "length")
        && let Ok(len) = vm.to_number(&len_v)
        && len.is_finite()
        && len >= 0.0
    {
        let mut paths = Vec::with_capacity(len as usize);
        for i in 0..(len as usize).min(64) {
            let item = vm.get(val, &i.to_string()).unwrap_or(Value::Undefined);
            let s = vm
                .to_string(&item)
                .map_err(|_| StorageError::DataError("invalid keyPath array item".into()))?;
            paths.push(s.to_string());
        }
        return Ok(Some(KeyPath::multi(paths)?));
    }
    let s = vm
        .to_string(val)
        .map_err(|_| StorageError::DataError("invalid keyPath".into()))?;
    Ok(Some(KeyPath::single(s.to_string())?))
}

fn js_string_array(vm: &mut Vm, val: &Value) -> Vec<String> {
    if val.is_nullish() {
        return Vec::new();
    }
    if val.as_object().is_none() {
        return vm.to_string(val).map(|s| vec![s.to_string()]).unwrap_or_default();
    }
    let len = vm.get(val, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as usize;
    let mut out = Vec::with_capacity(len.min(256));
    for i in 0..len.min(256) {
        if let Ok(item) = vm.get(val, &i.to_string())
            && let Ok(s) = vm.to_string(&item)
        {
            out.push(s.to_string());
        }
    }
    out
}

fn js_headers_vec(vm: &mut Vm, val: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if val.is_nullish() || val.as_object().is_none() {
        return out;
    }
    let len = vm.get(val, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as usize;
    for i in 0..len.min(256) {
        if let Ok(pair) = vm.get(val, &i.to_string())
            && let Ok(k) = vm.get(&pair, "0")
            && let Ok(v) = vm.get(&pair, "1")
            && let (Ok(ks), Ok(vs)) = (vm.to_string(&k), vm.to_string(&v))
        {
            out.push((ks.to_string(), vs.to_string()));
        }
    }
    out
}

fn js_cache_opts(vm: &mut Vm, val: &Value) -> CacheQueryOptions {
    if val.is_nullish() || val.as_object().is_none() {
        return CacheQueryOptions::default();
    }
    let b = |vm: &mut Vm, k: &str| {
        matches!(vm.get(val, k), Ok(Value::Bool(true)))
    };
    let cache_name = vm
        .get(val, "cacheName")
        .ok()
        .filter(|v| !v.is_nullish())
        .and_then(|v| vm.to_string(&v).ok())
        .map(|s| s.to_string());
    CacheQueryOptions {
        ignore_search: b(vm, "ignoreSearch"),
        ignore_method: b(vm, "ignoreMethod"),
        ignore_vary: b(vm, "ignoreVary"),
        cache_name,
    }
}

/// Installs `indexedDB`, `IDBKeyRange`, `caches`, and `navigator.storage` onto `vm.global`.
pub fn install_storage_apis(vm: &mut Vm, state: StorageHostState) {
    let g = vm.global;

    // ---- IndexedDB primitives ----
    {
        let f = vm.new_host_fn("__nirvanaIdbCmp", 2, |vm, _this, args, _| {
            let a = js_to_idb_key(vm, args.first().unwrap_or(&Value::Undefined))
                .map_err(|e| storage_err(vm, e))?;
            let b = js_to_idb_key(vm, args.get(1).unwrap_or(&Value::Undefined))
                .map_err(|e| storage_err(vm, e))?;
            let n = match a.cmp(&b) {
                std::cmp::Ordering::Less => -1.0,
                std::cmp::Ordering::Equal => 0.0,
                std::cmp::Ordering::Greater => 1.0,
            };
            Ok(Value::Number(n))
        });
        vm.define(g, Rc::from("__nirvanaIdbCmp"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbOpen", 2, move |vm, _this, args, _| {
            let name = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let ver = match args.get(1) {
                None | Some(Value::Undefined) | Some(Value::Null) => None,
                Some(v) => {
                    let n = vm.to_number(v)?;
                    if !n.is_finite() || n < 1.0 {
                        return Err(storage_err(
                            vm,
                            StorageError::DataError("version must be a positive integer".into()),
                        ));
                    }
                    Some(n as u64)
                }
            };
            let res = st
                .hub
                .idb
                .open(&st.origin(), name.as_ref(), ver)
                .map_err(|e| storage_err(vm, e))?;
            let obj = vm.new_object();
            if let Some(oref) = obj.as_object() {
                vm.define(oref, Rc::from("name"), Value::str(&res.name));
                vm.define(oref, Rc::from("oldVersion"), Value::Number(res.old_version as f64));
                vm.define(oref, Rc::from("newVersion"), Value::Number(res.new_version as f64));
                let tx_v = match res.upgrade_tx {
                    Some(id) => Value::Number(id.0 as f64),
                    None => Value::Null,
                };
                vm.define(oref, Rc::from("upgradeTx"), tx_v);
            }
            Ok(obj)
        });
        vm.define(g, Rc::from("__nirvanaIdbOpen"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbDeleteDb", 1, move |vm, _this, args, _| {
            let name = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let old = st
                .hub
                .idb
                .delete_database(&st.origin(), name.as_ref())
                .map_err(|e| storage_err(vm, e))?;
            Ok(Value::Number(old as f64))
        });
        vm.define(g, Rc::from("__nirvanaIdbDeleteDb"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbDatabases", 0, move |vm, _this, _args, _| {
            let list = st.hub.idb.databases(&st.origin());
            let mut items = Vec::with_capacity(list.len());
            for info in list {
                let obj = vm.new_object();
                if let Some(oref) = obj.as_object() {
                    vm.define(oref, Rc::from("name"), Value::str(&info.name));
                    vm.define(oref, Rc::from("version"), Value::Number(info.version as f64));
                }
                items.push(obj);
            }
            Ok(vm.new_array(items))
        });
        vm.define(g, Rc::from("__nirvanaIdbDatabases"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbStoreNames", 2, move |vm, _this, args, _| {
            let db = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let tx_opt = args.get(1).and_then(|v| vm.to_number(v).ok()).filter(|n| *n > 0.0);
            let names = if let Some(tid) = tx_opt {
                st.hub.idb.tx_store_names(TxId(tid as u64)).unwrap_or_default()
            } else {
                st.hub.idb.object_store_names(&st.origin(), db.as_ref())
            };
            let arr = names.iter().map(|s| Value::str(s)).collect();
            Ok(vm.new_array(arr))
        });
        vm.define(g, Rc::from("__nirvanaIdbStoreNames"), Value::Object(f));
    }

    {
        // __nirvanaIdbStoreSchema(txId, store) -> [keyPath, autoIncrement, [[name, keyPath, unique, multiEntry], ...]]
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbStoreSchema", 2, move |vm, _this, args, _| {
            let tid = args.first().map(|v| vm.to_number(v)).transpose()?.unwrap_or(0.0);
            let store = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let Ok((kp, auto, indexes)) = st.hub.idb.tx_store_schema(TxId(tid as u64), store.as_ref()) else {
                return Ok(Value::Null);
            };
            let kp = key_path_value(vm, kp.as_ref());
            let idx: Vec<Value> = indexes
                .iter()
                .map(|(n, k, u, m)| {
                    let k = key_path_value(vm, Some(k));
                    vm.new_array(vec![Value::str(n), k, Value::Bool(*u), Value::Bool(*m)])
                })
                .collect();
            let idx = vm.new_array(idx);
            Ok(vm.new_array(vec![kp, Value::Bool(auto), idx]))
        });
        vm.define(g, Rc::from("__nirvanaIdbStoreSchema"), Value::Object(f));
    }
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbBeginTx", 3, move |vm, _this, args, _| {
            let db = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let stores = js_string_array(vm, args.get(1).unwrap_or(&Value::Undefined));
            let mode_str = args
                .get(2)
                .map(|v| vm.to_string(v))
                .transpose()?
                .map(|s| s.to_string())
                .unwrap_or_else(|| "readonly".into());
            let mode = match mode_str.as_str() {
                "readonly" => TransactionMode::ReadOnly,
                "readwrite" => TransactionMode::ReadWrite,
                other => {
                    return Err(storage_err(
                        vm,
                        StorageError::DataError(format!("invalid transaction mode '{other}'")),
                    ));
                }
            };
            let tx = st
                .hub
                .idb
                .begin_tx(&st.origin(), db.as_ref(), &stores, mode)
                .map_err(|e| storage_err(vm, e))?;
            Ok(Value::Number(tx.0 as f64))
        });
        vm.define(g, Rc::from("__nirvanaIdbBeginTx"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbCommitTx", 1, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            st.hub.idb.commit_tx(tid).map_err(|e| storage_err(vm, e))?;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaIdbCommitTx"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbAbortTx", 1, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            let _ = st.hub.idb.abort_tx(tid);
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaIdbAbortTx"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbCreateStore", 4, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let kp = js_to_key_path(vm, args.get(2).unwrap_or(&Value::Null))
                .map_err(|e| storage_err(vm, e))?;
            let auto_increment = matches!(args.get(3), Some(Value::Bool(true)));
            st.hub
                .idb
                .create_object_store(tid, name.as_ref(), ObjectStoreOptions { key_path: kp, auto_increment })
                .map_err(|e| storage_err(vm, e))?;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaIdbCreateStore"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbDeleteStore", 2, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            st.hub
                .idb
                .delete_object_store(tid, name.as_ref())
                .map_err(|e| storage_err(vm, e))?;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaIdbDeleteStore"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbCreateIndex", 6, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            let store = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let idx = vm.to_string(args.get(2).unwrap_or(&Value::Undefined))?;
            let kp = js_to_key_path(vm, args.get(3).unwrap_or(&Value::Null))
                .map_err(|e| storage_err(vm, e))?
                .ok_or_else(|| storage_err(vm, StorageError::DataError("index requires keyPath".into())))?;
            let unique = matches!(args.get(4), Some(Value::Bool(true)));
            let multi_entry = matches!(args.get(5), Some(Value::Bool(true)));
            st.hub
                .idb
                .create_index(tid, store.as_ref(), idx.as_ref(), kp, IndexOptions { unique, multi_entry })
                .map_err(|e| storage_err(vm, e))?;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaIdbCreateIndex"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbDeleteIndex", 3, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            let store = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let idx = vm.to_string(args.get(2).unwrap_or(&Value::Undefined))?;
            st.hub
                .idb
                .delete_index(tid, store.as_ref(), idx.as_ref())
                .map_err(|e| storage_err(vm, e))?;
            Ok(Value::Undefined)
        });
        vm.define(g, Rc::from("__nirvanaIdbDeleteIndex"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbPut", 5, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            let store = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let val = args.get(2).cloned().unwrap_or(Value::Undefined);
            let key_arg = args.get(3).cloned().unwrap_or(Value::Undefined);
            let no_overwrite = matches!(args.get(4), Some(Value::Bool(true)));
            let rec = structured_serialize(vm, &val, &[]).map_err(|e| vm.type_error(&e.0))?;
            let key = if key_arg.is_nullish() {
                None
            } else {
                Some(js_to_idb_key(vm, &key_arg).map_err(|e| storage_err(vm, e))?)
            };
            let res_key = if no_overwrite {
                st.hub.idb.add(tid, store.as_ref(), rec, key)
            } else {
                st.hub.idb.put(tid, store.as_ref(), rec, key)
            }
            .map_err(|e| storage_err(vm, e))?;
            idb_key_to_js(vm, &res_key)
        });
        vm.define(g, Rc::from("__nirvanaIdbPut"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbQuery", 6, move |vm, _this, args, _| {
            let op = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let tid = TxId(vm.to_number(args.get(1).unwrap_or(&Value::Undefined))? as u64);
            let store = vm.to_string(args.get(2).unwrap_or(&Value::Undefined))?;
            let idx_arg = args.get(3).cloned().unwrap_or(Value::Null);
            let idx_name = if idx_arg.is_nullish() {
                None
            } else {
                Some(vm.to_string(&idx_arg)?.to_string())
            };
            let range = js_to_key_range(vm, args.get(4).unwrap_or(&Value::Null))
                .map_err(|e| storage_err(vm, e))?;
            let count = args
                .get(5)
                .filter(|v| !v.is_nullish())
                .and_then(|v| vm.to_number(v).ok())
                .map(|n| n.max(0.0) as usize);

            match (op.as_ref(), idx_name.as_deref()) {
                ("get", None) => match st.hub.idb.get(tid, store.as_ref(), &range).map_err(|e| storage_err(vm, e))? {
                    Some(rec) => structured_deserialize(vm, &rec).map_err(|e| vm.type_error(&e.0)),
                    None => Ok(Value::Undefined),
                },
                ("get", Some(iname)) => match st
                    .hub
                    .idb
                    .index_get(tid, store.as_ref(), iname, &range)
                    .map_err(|e| storage_err(vm, e))?
                {
                    Some(rec) => structured_deserialize(vm, &rec).map_err(|e| vm.type_error(&e.0)),
                    None => Ok(Value::Undefined),
                },
                ("getKey", None) => match st.hub.idb.get_key(tid, store.as_ref(), &range).map_err(|e| storage_err(vm, e))? {
                    Some(k) => idb_key_to_js(vm, &k),
                    None => Ok(Value::Undefined),
                },
                ("getKey", Some(iname)) => match st
                    .hub
                    .idb
                    .index_get_key(tid, store.as_ref(), iname, &range)
                    .map_err(|e| storage_err(vm, e))?
                {
                    Some(k) => idb_key_to_js(vm, &k),
                    None => Ok(Value::Undefined),
                },
                ("getAll", None) => {
                    let list = st
                        .hub
                        .idb
                        .get_all(tid, store.as_ref(), &range, count)
                        .map_err(|e| storage_err(vm, e))?;
                    let mut out = Vec::with_capacity(list.len());
                    for rec in &list {
                        out.push(structured_deserialize(vm, rec).map_err(|e| vm.type_error(&e.0))?);
                    }
                    Ok(vm.new_array(out))
                }
                ("getAll", Some(iname)) => {
                    let list = st
                        .hub
                        .idb
                        .index_get_all(tid, store.as_ref(), iname, &range, count)
                        .map_err(|e| storage_err(vm, e))?;
                    let mut out = Vec::with_capacity(list.len());
                    for rec in &list {
                        out.push(structured_deserialize(vm, rec).map_err(|e| vm.type_error(&e.0))?);
                    }
                    Ok(vm.new_array(out))
                }
                ("getAllKeys", None) => {
                    let list = st
                        .hub
                        .idb
                        .get_all_keys(tid, store.as_ref(), &range, count)
                        .map_err(|e| storage_err(vm, e))?;
                    let mut out = Vec::with_capacity(list.len());
                    for k in &list {
                        out.push(idb_key_to_js(vm, k)?);
                    }
                    Ok(vm.new_array(out))
                }
                ("getAllKeys", Some(iname)) => {
                    let list = st
                        .hub
                        .idb
                        .index_get_all_keys(tid, store.as_ref(), iname, &range, count)
                        .map_err(|e| storage_err(vm, e))?;
                    let mut out = Vec::with_capacity(list.len());
                    for k in &list {
                        out.push(idb_key_to_js(vm, k)?);
                    }
                    Ok(vm.new_array(out))
                }
                ("count", None) => {
                    let n = st.hub.idb.count(tid, store.as_ref(), &range).map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Number(n as f64))
                }
                ("count", Some(iname)) => {
                    let n = st
                        .hub
                        .idb
                        .index_count(tid, store.as_ref(), iname, &range)
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Number(n as f64))
                }
                ("delete", _) => {
                    st.hub.idb.delete(tid, store.as_ref(), &range).map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Undefined)
                }
                ("clear", _) => {
                    st.hub.idb.clear(tid, store.as_ref()).map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Undefined)
                }
                _ => Err(vm.type_error("unknown IDB query op")),
            }
        });
        vm.define(g, Rc::from("__nirvanaIdbQuery"), Value::Object(f));
    }

    // Cursor primitives
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbOpenCursor", 6, move |vm, _this, args, _| {
            let tid = TxId(vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64);
            let store = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let idx_arg = args.get(2).cloned().unwrap_or(Value::Null);
            let idx_name = if idx_arg.is_nullish() {
                None
            } else {
                Some(vm.to_string(&idx_arg)?.to_string())
            };
            let range = js_to_key_range(vm, args.get(3).unwrap_or(&Value::Null))
                .map_err(|e| storage_err(vm, e))?;
            let dir_str = args
                .get(4)
                .filter(|v| !v.is_nullish())
                .map(|v| vm.to_string(v))
                .transpose()?
                .map(|s| s.to_string())
                .unwrap_or_else(|| "next".into());
            let dir = CursorDirection::from_str_spec(&dir_str).map_err(|e| storage_err(vm, e))?;
            let key_only = matches!(args.get(5), Some(Value::Bool(true)));
            let cur = st
                .hub
                .idb
                .open_cursor(tid, store.as_ref(), idx_name.as_deref(), &range, dir, key_only)
                .map_err(|e| storage_err(vm, e))?;
            if cur.is_exhausted() {
                return Ok(Value::Null);
            }
            let cid = {
                let mut next = st.next_cursor.borrow_mut();
                let id = *next;
                *next += 1;
                id
            };
            let row = cursor_row_to_js(vm, cid, cur.current().unwrap())?;
            st.cursors.borrow_mut().insert(cid, cur);
            Ok(row)
        });
        vm.define(g, Rc::from("__nirvanaIdbOpenCursor"), Value::Object(f));
    }

    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaIdbCursorStep", 4, move |vm, _this, args, _| {
            let cid = vm.to_number(args.first().unwrap_or(&Value::Undefined))? as u64;
            let op = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
            let mut cursors = st.cursors.borrow_mut();
            let Some(cur) = cursors.get_mut(&cid) else {
                return Ok(Value::Null);
            };
            let next_row = match op.as_ref() {
                "advance" => {
                    let count = vm.to_number(args.get(2).unwrap_or(&Value::Number(1.0)))? as usize;
                    cur.advance(count).map_err(|e| storage_err(vm, e))?.cloned()
                }
                "continue" => {
                    let k_arg = args.get(2).cloned().unwrap_or(Value::Undefined);
                    let target = if k_arg.is_nullish() {
                        None
                    } else {
                        Some(js_to_idb_key(vm, &k_arg).map_err(|e| storage_err(vm, e))?)
                    };
                    cur.continue_to(target.as_ref())
                        .map_err(|e| storage_err(vm, e))?
                        .cloned()
                }
                "continuePrimaryKey" => {
                    let k = js_to_idb_key(vm, args.get(2).unwrap_or(&Value::Undefined))
                        .map_err(|e| storage_err(vm, e))?;
                    let pk = js_to_idb_key(vm, args.get(3).unwrap_or(&Value::Undefined))
                        .map_err(|e| storage_err(vm, e))?;
                    cur.continue_primary_key(&k, &pk)
                        .map_err(|e| storage_err(vm, e))?
                        .cloned()
                }
                _ => None,
            };
            match next_row {
                Some(entry) => cursor_row_to_js(vm, cid, &entry),
                None => {
                    cursors.remove(&cid);
                    Ok(Value::Null)
                }
            }
        });
        vm.define(g, Rc::from("__nirvanaIdbCursorStep"), Value::Object(f));
    }

    // ---- CacheStorage & Cache primitives ----
    {
        let st = state.clone();
        let f = vm.new_host_fn("__nirvanaCacheOp", 5, move |vm, _this, args, _| {
            let op = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let origin = st.origin();
            match op.as_ref() {
                "open" => {
                    let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    st.hub.caches.open(&origin, name.as_ref()).map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Bool(true))
                }
                "has" => {
                    let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    Ok(Value::Bool(st.hub.caches.has(&origin, name.as_ref())))
                }
                "deleteCache" => {
                    let name = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let ok = st
                        .hub
                        .caches
                        .delete_cache(&origin, name.as_ref())
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Bool(ok))
                }
                "keys" => {
                    let list = st.hub.caches.keys(&origin);
                    Ok(vm.new_array(list.iter().map(|s| Value::str(s)).collect()))
                }
                "put" => {
                    let cname = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let req_obj = args.get(2).cloned().unwrap_or(Value::Undefined);
                    let resp_obj = args.get(3).cloned().unwrap_or(Value::Undefined);
                    let req = js_to_cached_request(vm, &st, &req_obj)?;
                    let resp = js_to_cached_response(vm, &resp_obj)?;
                    st.hub
                        .caches
                        .put(&origin, cname.as_ref(), req, resp)
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Undefined)
                }
                "match" => {
                    let cname_v = args.get(1).cloned().unwrap_or(Value::Null);
                    let req_obj = args.get(2).cloned().unwrap_or(Value::Undefined);
                    let opts_v = args.get(3).cloned().unwrap_or(Value::Null);
                    let req = js_to_cached_request(vm, &st, &req_obj)?;
                    let mut opts = js_cache_opts(vm, &opts_v);
                    if !cname_v.is_nullish() {
                        opts.cache_name = Some(vm.to_string(&cname_v)?.to_string());
                    }
                    match st.hub.caches.match_request(&origin, &req, &opts) {
                        Some(resp) => cached_response_to_js(vm, &resp),
                        None => Ok(Value::Undefined),
                    }
                }
                "matchAll" => {
                    let cname = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let req_v = args.get(2).cloned().unwrap_or(Value::Null);
                    let opts_v = args.get(3).cloned().unwrap_or(Value::Null);
                    let req = if req_v.is_nullish() {
                        None
                    } else {
                        Some(js_to_cached_request(vm, &st, &req_v)?)
                    };
                    let opts = js_cache_opts(vm, &opts_v);
                    let list = st
                        .hub
                        .caches
                        .cache_match_all(&origin, cname.as_ref(), req.as_ref(), &opts);
                    let mut out = Vec::with_capacity(list.len());
                    for r in &list {
                        out.push(cached_response_to_js(vm, r)?);
                    }
                    Ok(vm.new_array(out))
                }
                "delete" => {
                    let cname = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let req = js_to_cached_request(vm, &st, args.get(2).unwrap_or(&Value::Undefined))?;
                    let opts = js_cache_opts(vm, args.get(3).unwrap_or(&Value::Null));
                    let ok = st
                        .hub
                        .caches
                        .cache_delete(&origin, cname.as_ref(), &req, &opts)
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Bool(ok))
                }
                "cacheKeys" => {
                    let cname = vm.to_string(args.get(1).unwrap_or(&Value::Undefined))?;
                    let req_v = args.get(2).cloned().unwrap_or(Value::Null);
                    let opts = js_cache_opts(vm, args.get(3).unwrap_or(&Value::Null));
                    let req = if req_v.is_nullish() {
                        None
                    } else {
                        Some(js_to_cached_request(vm, &st, &req_v)?)
                    };
                    let list = st
                        .hub
                        .caches
                        .cache_keys(&origin, cname.as_ref(), req.as_ref(), &opts);
                    let mut out = Vec::with_capacity(list.len());
                    for r in list {
                        let o = vm.new_object();
                        if let Some(oref) = o.as_object() {
                            vm.define(oref, Rc::from("url"), Value::str(&r.url));
                            vm.define(oref, Rc::from("method"), Value::str(&r.method));
                        }
                        out.push(o);
                    }
                    Ok(vm.new_array(out))
                }
                _ => Err(vm.type_error("unknown CacheStorage op")),
            }
        });
        vm.define(g, Rc::from("__nirvanaCacheOp"), Value::Object(f));
    }

    // ---- navigator.storage & OPFS primitives ----
    {
        let st = state;
        let f = vm.new_host_fn("__nirvanaStorageMgrOp", 5, move |vm, _this, args, _| {
            let op = vm.to_string(args.first().unwrap_or(&Value::Undefined))?;
            let origin = st.origin();
            match op.as_ref() {
                "estimate" => {
                    let est = st.hub.estimate(&origin, 0);
                    let details = vm.new_object();
                    if let Some(dref) = details.as_object() {
                        vm.define(dref, Rc::from("indexedDB"), Value::Number(est.usage_details.indexed_db as f64));
                        vm.define(dref, Rc::from("caches"), Value::Number(est.usage_details.caches as f64));
                        vm.define(dref, Rc::from("opfs"), Value::Number(est.usage_details.opfs as f64));
                    }
                    let obj = vm.new_object();
                    if let Some(oref) = obj.as_object() {
                        vm.define(oref, Rc::from("usage"), Value::Number(est.usage as f64));
                        vm.define(oref, Rc::from("quota"), Value::Number(est.quota as f64));
                        vm.define(oref, Rc::from("usageDetails"), details);
                    }
                    Ok(obj)
                }
                "persist" => Ok(Value::Bool(st.hub.quota.request_persist(&origin))),
                "persisted" => Ok(Value::Bool(st.hub.quota.is_persisted(&origin))),
                "opfsGetDir" => {
                    let parent = js_string_array(vm, args.get(1).unwrap_or(&Value::Null));
                    let name = vm.to_string(args.get(2).unwrap_or(&Value::Undefined))?;
                    let create = matches!(args.get(3), Some(Value::Bool(true)));
                    let path = st
                        .hub
                        .opfs
                        .get_directory(&origin, &parent, name.as_ref(), create)
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(vm.new_array(path.iter().map(|s| Value::str(s)).collect()))
                }
                "opfsGetFile" => {
                    let parent = js_string_array(vm, args.get(1).unwrap_or(&Value::Null));
                    let name = vm.to_string(args.get(2).unwrap_or(&Value::Undefined))?;
                    let create = matches!(args.get(3), Some(Value::Bool(true)));
                    let path = st
                        .hub
                        .opfs
                        .get_file(&origin, &parent, name.as_ref(), create)
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(vm.new_array(path.iter().map(|s| Value::str(s)).collect()))
                }
                "opfsRead" => {
                    let path = js_string_array(vm, args.get(1).unwrap_or(&Value::Null));
                    let (bytes, lm) = st
                        .hub
                        .opfs
                        .read_file(&origin, &path)
                        .map_err(|e| storage_err(vm, e))?;
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    let obj = vm.new_object();
                    if let Some(oref) = obj.as_object() {
                        vm.define(oref, Rc::from("text"), Value::str(&text));
                        vm.define(oref, Rc::from("size"), Value::Number(bytes.len() as f64));
                        vm.define(oref, Rc::from("lastModified"), Value::Number(lm as f64));
                    }
                    Ok(obj)
                }
                "opfsWrite" => {
                    let path = js_string_array(vm, args.get(1).unwrap_or(&Value::Null));
                    let text = vm.to_string(args.get(2).unwrap_or(&Value::Undefined))?;
                    st.hub
                        .opfs
                        .write_file(&origin, &path, text.as_bytes().to_vec())
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Undefined)
                }
                "opfsRemove" => {
                    let parent = js_string_array(vm, args.get(1).unwrap_or(&Value::Null));
                    let name = vm.to_string(args.get(2).unwrap_or(&Value::Undefined))?;
                    let recursive = matches!(args.get(3), Some(Value::Bool(true)));
                    st.hub
                        .opfs
                        .remove_entry(&origin, &parent, name.as_ref(), recursive)
                        .map_err(|e| storage_err(vm, e))?;
                    Ok(Value::Undefined)
                }
                "opfsList" => {
                    let path = js_string_array(vm, args.get(1).unwrap_or(&Value::Null));
                    let entries = st
                        .hub
                        .opfs
                        .list_entries(&origin, &path)
                        .map_err(|e| storage_err(vm, e))?;
                    let mut out = Vec::with_capacity(entries.len());
                    for e in entries {
                        let o = vm.new_object();
                        if let Some(oref) = o.as_object() {
                            vm.define(oref, Rc::from("name"), Value::str(&e.name));
                            vm.define(oref, Rc::from("kind"), Value::str(e.kind.as_str()));
                        }
                        out.push(o);
                    }
                    Ok(vm.new_array(out))
                }
                _ => Err(vm.type_error("unknown StorageManager op")),
            }
        });
        vm.define(g, Rc::from("__nirvanaStorageMgrOp"), Value::Object(f));
    }

    // Compiled once per thread, like the other preludes (not parsed again per realm).
    let _ = crate::host::eval_cached_prelude!(vm, STORAGE_APIS_JS, "nirvana:storage_apis");
}

fn cursor_row_to_js(vm: &mut Vm, cid: u64, entry: &nirvana_storage::CursorEntry) -> Result<Value, Value> {
    let key_js = idb_key_to_js(vm, &entry.key)?;
    let pk_js = idb_key_to_js(vm, &entry.primary_key)?;
    let val_js = match &entry.value {
        Some(rec) => structured_deserialize(vm, rec).map_err(|e| vm.type_error(&e.0))?,
        None => Value::Undefined,
    };
    let obj = vm.new_object();
    if let Some(oref) = obj.as_object() {
        vm.define(oref, Rc::from("id"), Value::Number(cid as f64));
        vm.define(oref, Rc::from("key"), key_js);
        vm.define(oref, Rc::from("primaryKey"), pk_js);
        vm.define(oref, Rc::from("value"), val_js);
    }
    Ok(obj)
}

fn js_to_cached_request(vm: &mut Vm, st: &StorageHostState, v: &Value) -> Result<CachedRequest, Value> {
    if v.as_object().is_some() {
        let raw_url = vm.get(v, "url").ok().and_then(|u| vm.to_string(&u).ok()).map(|s| s.to_string()).unwrap_or_default();
        let method = vm.get(v, "method").ok().and_then(|m| vm.to_string(&m).ok()).map(|s| s.to_string()).unwrap_or_else(|| "GET".into());
        let hdrs = vm.get(v, "__headers").ok().map(|h| js_headers_vec(vm, &h)).unwrap_or_default();
        return Ok(CachedRequest::new(st.resolve_url(&raw_url), method, hdrs));
    }
    let raw_url = vm.to_string(v)?;
    Ok(CachedRequest::get(st.resolve_url(raw_url.as_ref())))
}

fn js_to_cached_response(vm: &mut Vm, v: &Value) -> Result<CachedResponse, Value> {
    let status = vm.get(v, "status").ok().and_then(|s| vm.to_number(&s).ok()).unwrap_or(200.0) as u16;
    let status_text = vm.get(v, "statusText").ok().and_then(|s| vm.to_string(&s).ok()).map(|s| s.to_string()).unwrap_or_else(|| "OK".into());
    let url = vm.get(v, "url").ok().and_then(|s| vm.to_string(&s).ok()).map(|s| s.to_string()).unwrap_or_default();
    let hdrs = vm.get(v, "__headers").ok().map(|h| js_headers_vec(vm, &h)).unwrap_or_default();
    let body = vm.get(v, "__body").ok().and_then(|b| vm.to_string(&b).ok()).map(|s| s.as_bytes().to_vec()).unwrap_or_default();
    Ok(CachedResponse { url, status, status_text, headers: hdrs, body })
}

fn cached_response_to_js(vm: &mut Vm, resp: &CachedResponse) -> Result<Value, Value> {
    let obj = vm.new_object();
    if let Some(oref) = obj.as_object() {
        vm.define(oref, Rc::from("url"), Value::str(&resp.url));
        vm.define(oref, Rc::from("status"), Value::Number(resp.status as f64));
        vm.define(oref, Rc::from("statusText"), Value::str(&resp.status_text));
        vm.define(oref, Rc::from("ok"), Value::Bool((200..300).contains(&resp.status)));
        let text = String::from_utf8_lossy(&resp.body).into_owned();
        vm.define(oref, Rc::from("__body"), Value::str(&text));
        let mut hdr_arr = Vec::with_capacity(resp.headers.len());
        for (k, v) in &resp.headers {
            hdr_arr.push(vm.new_array(vec![Value::str(k), Value::str(v)]));
        }
        let arr = vm.new_array(hdr_arr);
        vm.define(oref, Rc::from("__headers"), arr);
    }
    Ok(obj)
}

const STORAGE_APIS_JS: &str = r#"
(function(g) {
    function makeEventTarget(obj) {
        obj._listeners = Object.create(null);
        obj.addEventListener = function(type, fn) {
            if (typeof fn !== 'function') return;
            (this._listeners[type] || (this._listeners[type] = [])).push(fn);
        };
        obj.removeEventListener = function(type, fn) {
            var list = this._listeners[type];
            if (!list) return;
            this._listeners[type] = list.filter(function(x) { return x !== fn; });
        };
        obj.dispatchEvent = function(ev) {
            var h = this['on' + ev.type];
            if (typeof h === 'function') h.call(this, ev);
            var list = (this._listeners[ev.type] || []).slice();
            for (var i = 0; i < list.length; i++) list[i].call(this, ev);
            return true;
        };
        return obj;
    }

    // ---- IDBKeyRange ----
    function IDBKeyRange(lower, upper, lowerOpen, upperOpen) {
        this.__nirvanaKeyRange = true;
        this.lower = lower;
        this.upper = upper;
        this.lowerOpen = !!lowerOpen;
        this.upperOpen = !!upperOpen;
    }
    IDBKeyRange.only = function(val) {
        __nirvanaIdbCmp(val, val);
        return new IDBKeyRange(val, val, false, false);
    };
    IDBKeyRange.lowerBound = function(lower, open) {
        __nirvanaIdbCmp(lower, lower);
        return new IDBKeyRange(lower, undefined, !!open, true);
    };
    IDBKeyRange.upperBound = function(upper, open) {
        __nirvanaIdbCmp(upper, upper);
        return new IDBKeyRange(undefined, upper, true, !!open);
    };
    IDBKeyRange.bound = function(lower, upper, lowerOpen, upperOpen) {
        var c = __nirvanaIdbCmp(lower, upper);
        if (c > 0 || (c === 0 && (lowerOpen || upperOpen))) {
            throw new TypeError('DataError: invalid IDBKeyRange.bound');
        }
        return new IDBKeyRange(lower, upper, !!lowerOpen, !!upperOpen);
    };
    IDBKeyRange.prototype.includes = function(key) {
        if (this.lower !== undefined) {
            var cl = __nirvanaIdbCmp(key, this.lower);
            if (cl < 0 || (cl === 0 && this.lowerOpen)) return false;
        }
        if (this.upper !== undefined) {
            var cu = __nirvanaIdbCmp(key, this.upper);
            if (cu > 0 || (cu === 0 && this.upperOpen)) return false;
        }
        return true;
    };
    g.IDBKeyRange = IDBKeyRange;

    // ---- IDBRequest / IDBCursor / IDBIndex / IDBObjectStore / IDBTransaction / IDBDatabase ----
    function IDBRequest(source, tx) {
        makeEventTarget(this);
        this.source = source || null;
        this.transaction = tx || null;
        this.result = undefined;
        this.error = null;
        this.readyState = 'pending';
        this.onsuccess = null;
        this.onerror = null;
    }
    g.IDBRequest = IDBRequest;

    function fireReq(req, ok, valOrErr) {
        req.readyState = 'done';
        if (ok) {
            req.result = valOrErr;
            req.dispatchEvent({ type: 'success', target: req });
        } else {
            req.error = valOrErr;
            req.dispatchEvent({ type: 'error', target: req });
        }
    }

    function scheduleReq(tx, fn) {
        var req = new IDBRequest(null, tx);
        if (tx) tx._pending++;
        Promise.resolve().then(function() {
            try {
                var res = fn();
                fireReq(req, true, res);
            } catch (e) {
                fireReq(req, false, e);
            } finally {
                if (tx) {
                    tx._pending--;
                    tx._maybeAutoCommit();
                }
            }
        });
        return req;
    }

    function IDBCursor(tx, source, storeName, row, direction, keyOnly) {
        this._tx = tx;
        this.source = source;
        this._storeName = storeName;
        this._id = row.id;
        this.key = row.key;
        this.primaryKey = row.primaryKey;
        if (!keyOnly) this.value = row.value;
        this.direction = direction || 'next';
        this._keyOnly = !!keyOnly;
        this._req = null;
    }
    IDBCursor.prototype._step = function(op, a, b) {
        var self = this;
        var req = self._req;
        self._tx._pending++;
        Promise.resolve().then(function() {
            try {
                var row = __nirvanaIdbCursorStep(self._id, op, a, b);
                if (row === null) {
                    fireReq(req, true, null);
                } else {
                    self.key = row.key;
                    self.primaryKey = row.primaryKey;
                    if (!self._keyOnly) self.value = row.value;
                    fireReq(req, true, self);
                }
            } catch (e) {
                fireReq(req, false, e);
            } finally {
                self._tx._pending--;
                self._tx._maybeAutoCommit();
            }
        });
    };
    IDBCursor.prototype.continue = function(key) { this._step('continue', key); };
    IDBCursor.prototype.advance = function(count) { this._step('advance', count); };
    IDBCursor.prototype.continuePrimaryKey = function(key, pk) { this._step('continuePrimaryKey', key, pk); };
    IDBCursor.prototype.update = function(val) {
        var self = this;
        return scheduleReq(self._tx, function() {
            return __nirvanaIdbPut(self._tx._id, self._storeName, val, self.primaryKey, false);
        });
    };
    IDBCursor.prototype.delete = function() {
        var self = this;
        return scheduleReq(self._tx, function() {
            return __nirvanaIdbQuery('delete', self._tx._id, self._storeName, null, self.primaryKey, null);
        });
    };
    g.IDBCursor = IDBCursor;

    function IDBIndex(store, name) {
        this.objectStore = store;
        this.name = name;
        this._tx = store.transaction;
    }
    IDBIndex.prototype.get = function(q) {
        var s = this;
        return scheduleReq(s._tx, function() { return __nirvanaIdbQuery('get', s._tx._id, s.objectStore.name, s.name, q, null); });
    };
    IDBIndex.prototype.getKey = function(q) {
        var s = this;
        return scheduleReq(s._tx, function() { return __nirvanaIdbQuery('getKey', s._tx._id, s.objectStore.name, s.name, q, null); });
    };
    IDBIndex.prototype.getAll = function(q, count) {
        var s = this;
        return scheduleReq(s._tx, function() { return __nirvanaIdbQuery('getAll', s._tx._id, s.objectStore.name, s.name, q, count); });
    };
    IDBIndex.prototype.getAllKeys = function(q, count) {
        var s = this;
        return scheduleReq(s._tx, function() { return __nirvanaIdbQuery('getAllKeys', s._tx._id, s.objectStore.name, s.name, q, count); });
    };
    IDBIndex.prototype.count = function(q) {
        var s = this;
        return scheduleReq(s._tx, function() { return __nirvanaIdbQuery('count', s._tx._id, s.objectStore.name, s.name, q, null); });
    };
    IDBIndex.prototype.openCursor = function(q, dir) {
        var s = this;
        var d = dir || 'next';
        var req = new IDBRequest(s, s._tx);
        s._tx._pending++;
        Promise.resolve().then(function() {
            try {
                var row = __nirvanaIdbOpenCursor(s._tx._id, s.objectStore.name, s.name, q, d, false);
                if (row === null) { fireReq(req, true, null); }
                else {
                    var cur = new IDBCursor(s._tx, s, s.objectStore.name, row, d, false);
                    cur._req = req;
                    fireReq(req, true, cur);
                }
            } catch (e) { fireReq(req, false, e); }
            finally { s._tx._pending--; s._tx._maybeAutoCommit(); }
        });
        return req;
    };
    IDBIndex.prototype.openKeyCursor = function(q, dir) {
        var s = this;
        var d = dir || 'next';
        var req = new IDBRequest(s, s._tx);
        s._tx._pending++;
        Promise.resolve().then(function() {
            try {
                var row = __nirvanaIdbOpenCursor(s._tx._id, s.objectStore.name, s.name, q, d, true);
                if (row === null) { fireReq(req, true, null); }
                else {
                    var cur = new IDBCursor(s._tx, s, s.objectStore.name, row, d, true);
                    cur._req = req;
                    fireReq(req, true, cur);
                }
            } catch (e) { fireReq(req, false, e); }
            finally { s._tx._pending--; s._tx._maybeAutoCommit(); }
        });
        return req;
    };
    g.IDBIndex = IDBIndex;

    function IDBObjectStore(tx, name) {
        this.transaction = tx;
        this.name = name;
    }
    function storeSchema(store) {
        var s = store.transaction && store.transaction._id ? __nirvanaIdbStoreSchema(store.transaction._id, store.name) : null;
        return s || [null, false, []];
    }
    Object.defineProperty(IDBObjectStore.prototype, 'keyPath', { get: function() { return storeSchema(this)[0]; }, configurable: true });
    Object.defineProperty(IDBObjectStore.prototype, 'autoIncrement', { get: function() { return storeSchema(this)[1]; }, configurable: true });
    Object.defineProperty(IDBObjectStore.prototype, 'indexNames', { get: function() { return nameList(storeSchema(this)[2].map(function(i) { return i[0]; })); }, configurable: true });
    function indexSchema(index) {
        var all = storeSchema(index.objectStore)[2];
        for (var i = 0; i < all.length; i++) if (all[i][0] === index.name) return all[i];
        return [index.name, null, false, false];
    }
    Object.defineProperty(IDBIndex.prototype, 'keyPath', { get: function() { return indexSchema(this)[1]; }, configurable: true });
    Object.defineProperty(IDBIndex.prototype, 'unique', { get: function() { return indexSchema(this)[2]; }, configurable: true });
    Object.defineProperty(IDBIndex.prototype, 'multiEntry', { get: function() { return indexSchema(this)[3]; }, configurable: true });
    IDBObjectStore.prototype.put = function(val, key) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbPut(s.transaction._id, s.name, val, key, false); });
    };
    IDBObjectStore.prototype.add = function(val, key) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbPut(s.transaction._id, s.name, val, key, true); });
    };
    IDBObjectStore.prototype.get = function(q) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbQuery('get', s.transaction._id, s.name, null, q, null); });
    };
    IDBObjectStore.prototype.getKey = function(q) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbQuery('getKey', s.transaction._id, s.name, null, q, null); });
    };
    IDBObjectStore.prototype.getAll = function(q, count) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbQuery('getAll', s.transaction._id, s.name, null, q, count); });
    };
    IDBObjectStore.prototype.getAllKeys = function(q, count) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbQuery('getAllKeys', s.transaction._id, s.name, null, q, count); });
    };
    IDBObjectStore.prototype.count = function(q) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbQuery('count', s.transaction._id, s.name, null, q, null); });
    };
    IDBObjectStore.prototype.delete = function(q) {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbQuery('delete', s.transaction._id, s.name, null, q, null); });
    };
    IDBObjectStore.prototype.clear = function() {
        var s = this;
        return scheduleReq(s.transaction, function() { return __nirvanaIdbQuery('clear', s.transaction._id, s.name, null, null, null); });
    };
    IDBObjectStore.prototype.createIndex = function(name, keyPath, opts) {
        __nirvanaIdbCreateIndex(this.transaction._id, this.name, String(name), keyPath, !!(opts && opts.unique), !!(opts && opts.multiEntry));
        return new IDBIndex(this, String(name));
    };
    IDBObjectStore.prototype.deleteIndex = function(name) {
        __nirvanaIdbDeleteIndex(this.transaction._id, this.name, String(name));
    };
    IDBObjectStore.prototype.index = function(name) {
        return new IDBIndex(this, String(name));
    };
    IDBObjectStore.prototype.openCursor = function(q, dir) {
        var s = this;
        var d = dir || 'next';
        var req = new IDBRequest(s, s.transaction);
        s.transaction._pending++;
        Promise.resolve().then(function() {
            try {
                var row = __nirvanaIdbOpenCursor(s.transaction._id, s.name, null, q, d, false);
                if (row === null) { fireReq(req, true, null); }
                else {
                    var cur = new IDBCursor(s.transaction, s, s.name, row, d, false);
                    cur._req = req;
                    fireReq(req, true, cur);
                }
            } catch (e) { fireReq(req, false, e); }
            finally { s.transaction._pending--; s.transaction._maybeAutoCommit(); }
        });
        return req;
    };
    IDBObjectStore.prototype.openKeyCursor = function(q, dir) {
        var s = this;
        var d = dir || 'next';
        var req = new IDBRequest(s, s.transaction);
        s.transaction._pending++;
        Promise.resolve().then(function() {
            try {
                var row = __nirvanaIdbOpenCursor(s.transaction._id, s.name, null, q, d, true);
                if (row === null) { fireReq(req, true, null); }
                else {
                    var cur = new IDBCursor(s.transaction, s, s.name, row, d, true);
                    cur._req = req;
                    fireReq(req, true, cur);
                }
            } catch (e) { fireReq(req, false, e); }
            finally { s.transaction._pending--; s.transaction._maybeAutoCommit(); }
        });
        return req;
    };
    g.IDBObjectStore = IDBObjectStore;

    // A DOMStringList: a frozen-order list of names with item() and contains().
    function nameList(arr) {
        var list = Array.prototype.slice.call(arr || []).map(String).sort();
        Object.defineProperty(list, 'item', { value: function(i) { return i >= 0 && i < list.length ? list[i] : null; } });
        Object.defineProperty(list, 'contains', { value: function(s) { return list.indexOf(String(s)) !== -1; } });
        return list;
    }
    function IDBTransaction(db, id, mode, storeNames) {
        makeEventTarget(this);
        this.db = db;
        this._id = id;
        this.mode = mode;
        this._storeNames = storeNames;
        this._pending = 0;
        this._finished = false;
        this.oncomplete = null;
        this.onabort = null;
        this.onerror = null;
        var self = this;
        if (mode !== 'versionchange') {
            Promise.resolve().then(function() { self._maybeAutoCommit(); });
        }
    }
    IDBTransaction.prototype.objectStore = function(name) {
        return new IDBObjectStore(this, String(name));
    };
    IDBTransaction.prototype.commit = function() {
        if (this._finished) return;
        this._finished = true;
        __nirvanaIdbCommitTx(this._id);
        this.dispatchEvent({ type: 'complete', target: this });
    };
    IDBTransaction.prototype.abort = function() {
        if (this._finished) return;
        this._finished = true;
        __nirvanaIdbAbortTx(this._id);
        this.dispatchEvent({ type: 'abort', target: this });
    };
    IDBTransaction.prototype._maybeAutoCommit = function() {
        var self = this;
        if (self._finished || self._pending > 0 || self.mode === 'versionchange') return;
        Promise.resolve().then(function() {
            if (!self._finished && self._pending === 0) {
                self.commit();
            }
        });
    };
    // The stores in scope; a versionchange transaction sees the database's stores as the
    // upgrade creates and deletes them.
    Object.defineProperty(IDBTransaction.prototype, 'objectStoreNames', {
        get: function() { return this.mode === 'versionchange' && this.db ? this.db.objectStoreNames : nameList(this._storeNames); },
        configurable: true
    });
    g.IDBTransaction = IDBTransaction;

    function IDBDatabase(name, version, upgradeTxId) {
        makeEventTarget(this);
        this.name = name;
        this.version = version;
        this._upgradeTxId = upgradeTxId || 0;
    }
    Object.defineProperty(IDBDatabase.prototype, 'objectStoreNames', {
        get: function() {
            return nameList(__nirvanaIdbStoreNames(this.name, this._upgradeTxId));
        }
    });
    IDBDatabase.prototype.createObjectStore = function(name, opts) {
        var kp = (opts && opts.keyPath !== undefined) ? opts.keyPath : null;
        var ai = !!(opts && opts.autoIncrement);
        __nirvanaIdbCreateStore(this._upgradeTxId, String(name), kp, ai);
        return new IDBObjectStore({ _id: this._upgradeTxId, db: this, mode: 'versionchange', _pending: 0, _finished: false, _maybeAutoCommit: function(){} }, String(name));
    };
    IDBDatabase.prototype.deleteObjectStore = function(name) {
        __nirvanaIdbDeleteStore(this._upgradeTxId, String(name));
    };
    IDBDatabase.prototype.transaction = function(stores, mode) {
        var list = Array.isArray(stores) ? stores.map(String) : [String(stores)];
        var m = mode || 'readonly';
        var tid = __nirvanaIdbBeginTx(this.name, list, m);
        return new IDBTransaction(this, tid, m, list);
    };
    IDBDatabase.prototype.close = function() {};
    g.IDBDatabase = IDBDatabase;

    g.indexedDB = {
        cmp: function(a, b) { return __nirvanaIdbCmp(a, b); },
        databases: function() { return Promise.resolve(__nirvanaIdbDatabases()); },
        open: function(name, version) {
            var req = new IDBRequest(null, null);
            req.onupgradeneeded = null;
            req.onblocked = null;
            Promise.resolve().then(function() {
                try {
                    var info = __nirvanaIdbOpen(String(name), version);
                    var db = new IDBDatabase(info.name, info.newVersion, info.upgradeTx || 0);
                    if (info.upgradeTx !== null) {
                        var utx = new IDBTransaction(db, info.upgradeTx, 'versionchange', []);
                        req.transaction = utx;
                        req.result = db;
                        req.dispatchEvent({
                            type: 'upgradeneeded',
                            target: req,
                            oldVersion: info.oldVersion,
                            newVersion: info.newVersion
                        });
                        if (!utx._finished) {
                            utx.commit();
                        }
                        db._upgradeTxId = 0;
                    }
                    fireReq(req, true, db);
                } catch (e) {
                    fireReq(req, false, e);
                }
            });
            return req;
        },
        deleteDatabase: function(name) {
            var req = new IDBRequest(null, null);
            Promise.resolve().then(function() {
                try {
                    var oldV = __nirvanaIdbDeleteDb(String(name));
                    req.readyState = 'done';
                    req.result = undefined;
                    req.dispatchEvent({ type: 'success', target: req, oldVersion: oldV, newVersion: null });
                } catch (e) {
                    fireReq(req, false, e);
                }
            });
            return req;
        }
    };

    // ---- CacheStorage & Cache ----
    function packReq(req) {
        if (typeof req === 'string') return { url: req, method: 'GET', __headers: [] };
        var hdrs = [];
        if (req && req.headers) {
            if (typeof req.headers.forEach === 'function') {
                req.headers.forEach(function(v, k) { hdrs.push([String(k), String(v)]); });
            } else if (typeof req.headers === 'object') {
                var ks = Object.keys(req.headers);
                for (var i = 0; i < ks.length; i++) hdrs.push([ks[i], String(req.headers[ks[i]])]);
            }
        }
        return { url: String((req && req.url) || ''), method: String((req && req.method) || 'GET'), __headers: hdrs };
    }

    function unwrapCachedResp(raw) {
        if (!raw) return undefined;
        var hmap = Object.create(null);
        var hlist = raw.__headers || [];
        for (var i = 0; i < hlist.length; i++) hmap[hlist[i][0].toLowerCase()] = hlist[i][1];
        var headers = {
            get: function(k) { var v = hmap[String(k).toLowerCase()]; return v === undefined ? null : v; },
            has: function(k) { return String(k).toLowerCase() in hmap; },
            forEach: function(cb) { for (var j = 0; j < hlist.length; j++) cb(hlist[j][1], hlist[j][0], headers); }
        };
        var bodyStr = raw.__body || '';
        return {
            url: raw.url,
            status: raw.status,
            statusText: raw.statusText,
            ok: raw.ok,
            headers: headers,
            text: function() { return Promise.resolve(bodyStr); },
            json: function() { return Promise.resolve(JSON.parse(bodyStr)); },
            clone: function() { return unwrapCachedResp(raw); }
        };
    }

    function Cache(name) { this._name = name; }
    Cache.prototype.put = function(req, resp) {
        var self = this;
        var pr = packReq(req);
        var readBody = (resp && typeof resp.text === 'function') ? resp.text() : Promise.resolve(String((resp && resp.body) || ''));
        return readBody.then(function(bodyText) {
            var hdrs = [];
            if (resp && resp.headers) {
                if (typeof resp.headers.forEach === 'function') {
                    resp.headers.forEach(function(v, k) { hdrs.push([String(k), String(v)]); });
                } else if (typeof resp.headers === 'object') {
                    var ks = Object.keys(resp.headers);
                    for (var i = 0; i < ks.length; i++) hdrs.push([ks[i], String(resp.headers[ks[i]])]);
                }
            }
            __nirvanaCacheOp('put', self._name, pr, {
                url: (resp && resp.url) || pr.url,
                status: (resp && resp.status != null) ? resp.status : 200,
                statusText: (resp && resp.statusText) || 'OK',
                __headers: hdrs,
                __body: bodyText
            });
        });
    };
    Cache.prototype.match = function(req, opts) {
        var r = __nirvanaCacheOp('match', this._name, packReq(req), opts || null);
        return Promise.resolve(unwrapCachedResp(r));
    };
    Cache.prototype.matchAll = function(req, opts) {
        var list = __nirvanaCacheOp('matchAll', this._name, req == null ? null : packReq(req), opts || null);
        return Promise.resolve(list.map(unwrapCachedResp));
    };
    Cache.prototype.delete = function(req, opts) {
        return Promise.resolve(__nirvanaCacheOp('delete', this._name, packReq(req), opts || null));
    };
    Cache.prototype.keys = function(req, opts) {
        return Promise.resolve(__nirvanaCacheOp('cacheKeys', this._name, req == null ? null : packReq(req), opts || null));
    };
    Cache.prototype.add = function(req) {
        var self = this;
        return g.fetch(req).then(function(resp) {
            if (!resp.ok) throw new TypeError('Cache.add failed: status ' + resp.status);
            return self.put(req, resp);
        });
    };
    Cache.prototype.addAll = function(reqs) {
        var self = this;
        return Promise.all((reqs || []).map(function(r) { return self.add(r); })).then(function() {});
    };
    g.Cache = Cache;

    g.caches = {
        open: function(name) {
            var n = String(name);
            __nirvanaCacheOp('open', n);
            return Promise.resolve(new Cache(n));
        },
        has: function(name) { return Promise.resolve(__nirvanaCacheOp('has', String(name))); },
        delete: function(name) { return Promise.resolve(__nirvanaCacheOp('deleteCache', String(name))); },
        keys: function() { return Promise.resolve(__nirvanaCacheOp('keys')); },
        match: function(req, opts) {
            var r = __nirvanaCacheOp('match', null, packReq(req), opts || null);
            return Promise.resolve(unwrapCachedResp(r));
        }
    };

    // ---- navigator.storage (StorageManager + OPFS) ----
    function FileSystemFileHandle(path) {
        this.kind = 'file';
        this.name = path[path.length - 1] || '';
        this._path = path;
    }
    FileSystemFileHandle.prototype.getFile = function() {
        var data = __nirvanaStorageMgrOp('opfsRead', this._path);
        var name = this.name;
        return Promise.resolve({
            name: name,
            size: data.size,
            lastModified: data.lastModified,
            text: function() { return Promise.resolve(data.text); }
        });
    };
    FileSystemFileHandle.prototype.createWritable = function() {
        var path = this._path;
        var chunks = [];
        return Promise.resolve({
            write: function(data) { chunks.push(String(data)); return Promise.resolve(); },
            close: function() {
                __nirvanaStorageMgrOp('opfsWrite', path, chunks.join(''));
                return Promise.resolve();
            }
        });
    };

    function FileSystemDirectoryHandle(path) {
        this.kind = 'directory';
        this.name = path.length ? path[path.length - 1] : '';
        this._path = path;
    }
    FileSystemDirectoryHandle.prototype.getDirectoryHandle = function(name, opts) {
        var next = __nirvanaStorageMgrOp('opfsGetDir', this._path, String(name), !!(opts && opts.create));
        return Promise.resolve(new FileSystemDirectoryHandle(next));
    };
    FileSystemDirectoryHandle.prototype.getFileHandle = function(name, opts) {
        var next = __nirvanaStorageMgrOp('opfsGetFile', this._path, String(name), !!(opts && opts.create));
        return Promise.resolve(new FileSystemFileHandle(next));
    };
    FileSystemDirectoryHandle.prototype.removeEntry = function(name, opts) {
        __nirvanaStorageMgrOp('opfsRemove', this._path, String(name), !!(opts && opts.recursive));
        return Promise.resolve();
    };
    FileSystemDirectoryHandle.prototype.entries = function() {
        var list = __nirvanaStorageMgrOp('opfsList', this._path);
        var base = this._path;
        var pairs = list.map(function(e) {
            var p = base.concat([e.name]);
            var h = e.kind === 'directory' ? new FileSystemDirectoryHandle(p) : new FileSystemFileHandle(p);
            return [e.name, h];
        });
        return pairs;
    };

    if (g.navigator && typeof g.navigator === 'object') {
        g.navigator.storage = {
            estimate: function() { return Promise.resolve(__nirvanaStorageMgrOp('estimate')); },
            persist: function() { return Promise.resolve(__nirvanaStorageMgrOp('persist')); },
            persisted: function() { return Promise.resolve(__nirvanaStorageMgrOp('persisted')); },
            getDirectory: function() { return Promise.resolve(new FileSystemDirectoryHandle([])); }
        };
    }
})(globalThis);
"#;
