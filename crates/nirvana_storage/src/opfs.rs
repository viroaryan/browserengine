//! Origin Private File System (OPFS — W3C File System Standard `navigator.storage.getDirectory()`).
//!
//! Provides origin-sandboxed hierarchical directories & files with path-traversal protection,
//! random-access read/write/truncate, atomic swap writes, and optional disk persistence.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::key::StorageError;
use crate::wal::{BinReader, BinWriter, origin_dir_name, read_verified_snapshot, write_atomic_snapshot};

/// Kind of OPFS filesystem entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpfsKind {
    File,
    Directory,
}

impl OpfsKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
        }
    }
}

/// Entry metadata returned by `directory.entries()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpfsEntryInfo {
    pub name: String,
    pub kind: OpfsKind,
    pub size: u64,
    pub last_modified_ms: u64,
}

#[derive(Debug, Clone)]
enum OpfsNode {
    File { data: Vec<u8>, last_modified_ms: u64 },
    Dir(BTreeMap<String, OpfsNode>),
}

impl OpfsNode {
    fn new_dir() -> Self {
        Self::Dir(BTreeMap::new())
    }

    fn approx_bytes(&self) -> u64 {
        match self {
            Self::File { data, .. } => data.len() as u64 + 16,
            Self::Dir(children) => {
                32 + children
                    .iter()
                    .map(|(k, v)| k.len() as u64 + v.approx_bytes())
                    .sum::<u64>()
            }
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Validates a single OPFS entry name per W3C File System Standard §2.2 ("valid file name"):
/// forbids empty strings, `.`, `..`, `/`, `\`, and NUL bytes.
pub fn validate_entry_name(name: &str) -> Result<(), StorageError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(StorageError::DataError(format!("invalid OPFS entry name '{name}'")));
    }
    Ok(())
}

#[derive(Default)]
struct OpfsInner {
    root_dir: Option<PathBuf>,
    origins: HashMap<String, OpfsNode>,
}

/// Thread-safe, origin-partitioned Origin Private File System.
#[derive(Clone)]
pub struct OpfsEngine {
    inner: Arc<Mutex<OpfsInner>>,
}

impl Default for OpfsEngine {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl OpfsEngine {
    pub fn in_memory() -> Self {
        Self { inner: Arc::new(Mutex::new(OpfsInner::default())) }
    }

    pub fn persistent(root_dir: impl AsRef<Path>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(OpfsInner {
                root_dir: Some(root_dir.as_ref().to_path_buf()),
                origins: HashMap::new(),
            })),
        }
    }

    fn snapshot_path(root: &Path, origin: &str) -> PathBuf {
        root.join("opfs").join(origin_dir_name(origin)).join("opfs.nsdb")
    }

    fn ensure_loaded(st: &mut OpfsInner, origin: &str) {
        if st.origins.contains_key(origin) {
            return;
        }
        let mut node = OpfsNode::new_dir();
        if let Some(ref root) = st.root_dir {
            let path = Self::snapshot_path(root, origin);
            if let Ok(Some(bytes)) = read_verified_snapshot(&path)
                && let Ok(decoded) = decode_node(&mut BinReader::new(&bytes))
            {
                node = decoded;
            }
        }
        st.origins.insert(origin.to_string(), node);
    }

    fn persist_origin(st: &OpfsInner, origin: &str) -> Result<(), StorageError> {
        if let Some(ref root) = st.root_dir
            && let Some(node) = st.origins.get(origin)
        {
            let mut w = BinWriter::new();
            encode_node(node, &mut w);
            write_atomic_snapshot(&Self::snapshot_path(root, origin), &w.buf)?;
        }
        Ok(())
    }

    fn dir_mut<'a>(
        root: &'a mut OpfsNode,
        dir_path: &[String],
    ) -> Result<&'a mut BTreeMap<String, OpfsNode>, StorageError> {
        let mut cur = root;
        for seg in dir_path {
            validate_entry_name(seg)?;
            let OpfsNode::Dir(map) = cur else {
                return Err(StorageError::InvalidStateError("path component is not a directory".into()));
            };
            cur = map
                .get_mut(seg)
                .ok_or_else(|| StorageError::NotFoundError(format!("directory '{seg}' not found")))?;
        }
        match cur {
            OpfsNode::Dir(map) => Ok(map),
            OpfsNode::File { .. } => {
                Err(StorageError::InvalidStateError("target is a file, not a directory".into()))
            }
        }
    }

    fn dir_ref<'a>(
        root: &'a OpfsNode,
        dir_path: &[String],
    ) -> Result<&'a BTreeMap<String, OpfsNode>, StorageError> {
        let mut cur = root;
        for seg in dir_path {
            validate_entry_name(seg)?;
            let OpfsNode::Dir(map) = cur else {
                return Err(StorageError::InvalidStateError("path component is not a directory".into()));
            };
            cur = map
                .get(seg)
                .ok_or_else(|| StorageError::NotFoundError(format!("directory '{seg}' not found")))?;
        }
        match cur {
            OpfsNode::Dir(map) => Ok(map),
            OpfsNode::File { .. } => {
                Err(StorageError::InvalidStateError("target is a file, not a directory".into()))
            }
        }
    }

    /// Gets or creates a child directory (`dirHandle.getDirectoryHandle(name, { create })`).
    pub fn get_directory(
        &self,
        origin: &str,
        parent: &[String],
        name: &str,
        create: bool,
    ) -> Result<Vec<String>, StorageError> {
        validate_entry_name(name)?;
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get_mut(origin).unwrap();
        let map = Self::dir_mut(root, parent)?;
        let mut created = false;
        match map.get(name) {
            Some(OpfsNode::Dir(_)) => {}
            Some(OpfsNode::File { .. }) => {
                return Err(StorageError::InvalidStateError(format!(
                    "entry '{name}' exists as a file, not a directory"
                )));
            }
            None if create => {
                map.insert(name.to_string(), OpfsNode::new_dir());
                created = true;
            }
            None => return Err(StorageError::NotFoundError(format!("directory '{name}' not found"))),
        }
        if created {
            Self::persist_origin(&st, origin)?;
        }
        let mut out = parent.to_vec();
        out.push(name.to_string());
        Ok(out)
    }

    /// Gets or creates a child file (`dirHandle.getFileHandle(name, { create })`).
    pub fn get_file(
        &self,
        origin: &str,
        parent: &[String],
        name: &str,
        create: bool,
    ) -> Result<Vec<String>, StorageError> {
        validate_entry_name(name)?;
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get_mut(origin).unwrap();
        let map = Self::dir_mut(root, parent)?;
        let mut created = false;
        match map.get(name) {
            Some(OpfsNode::File { .. }) => {}
            Some(OpfsNode::Dir(_)) => {
                return Err(StorageError::InvalidStateError(format!(
                    "entry '{name}' exists as a directory, not a file"
                )));
            }
            None if create => {
                map.insert(
                    name.to_string(),
                    OpfsNode::File { data: Vec::new(), last_modified_ms: now_ms() },
                );
                created = true;
            }
            None => return Err(StorageError::NotFoundError(format!("file '{name}' not found"))),
        }
        if created {
            Self::persist_origin(&st, origin)?;
        }
        let mut out = parent.to_vec();
        out.push(name.to_string());
        Ok(out)
    }

    /// Removes a file or directory (`dirHandle.removeEntry(name, { recursive })`).
    pub fn remove_entry(
        &self,
        origin: &str,
        parent: &[String],
        name: &str,
        recursive: bool,
    ) -> Result<(), StorageError> {
        validate_entry_name(name)?;
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get_mut(origin).unwrap();
        let map = Self::dir_mut(root, parent)?;
        match map.get(name) {
            None => return Err(StorageError::NotFoundError(format!("entry '{name}' not found"))),
            Some(OpfsNode::Dir(children)) if !children.is_empty() && !recursive => {
                return Err(StorageError::InvalidStateError(format!(
                    "directory '{name}' is not empty (pass recursive: true)"
                )));
            }
            _ => {}
        }
        map.remove(name);
        Self::persist_origin(&st, origin)
    }

    /// Lists entries inside `dir_path`.
    pub fn list_entries(
        &self,
        origin: &str,
        dir_path: &[String],
    ) -> Result<Vec<OpfsEntryInfo>, StorageError> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get(origin).unwrap();
        let map = Self::dir_ref(root, dir_path)?;
        Ok(map
            .iter()
            .map(|(name, node)| match node {
                OpfsNode::File { data, last_modified_ms } => OpfsEntryInfo {
                    name: name.clone(),
                    kind: OpfsKind::File,
                    size: data.len() as u64,
                    last_modified_ms: *last_modified_ms,
                },
                OpfsNode::Dir(_) => OpfsEntryInfo {
                    name: name.clone(),
                    kind: OpfsKind::Directory,
                    size: 0,
                    last_modified_ms: 0,
                },
            })
            .collect())
    }

    /// Reads the entire contents of a file handle (`fileHandle.getFile()`).
    pub fn read_file(&self, origin: &str, path: &[String]) -> Result<(Vec<u8>, u64), StorageError> {
        let Some((name, parent)) = path.split_last() else {
            return Err(StorageError::InvalidStateError("cannot read root directory as file".into()));
        };
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get(origin).unwrap();
        let map = Self::dir_ref(root, parent)?;
        match map.get(name) {
            Some(OpfsNode::File { data, last_modified_ms }) => Ok((data.clone(), *last_modified_ms)),
            Some(OpfsNode::Dir(_)) => {
                Err(StorageError::InvalidStateError(format!("'{name}' is a directory")))
            }
            None => Err(StorageError::NotFoundError(format!("file '{name}' not found"))),
        }
    }

    /// Replaces the entire file contents atomically (`writable.write` + `close`).
    pub fn write_file(
        &self,
        origin: &str,
        path: &[String],
        bytes: Vec<u8>,
    ) -> Result<(), StorageError> {
        let Some((name, parent)) = path.split_last() else {
            return Err(StorageError::InvalidStateError("cannot write root directory as file".into()));
        };
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get_mut(origin).unwrap();
        let map = Self::dir_mut(root, parent)?;
        match map.get_mut(name) {
            Some(OpfsNode::File { data, last_modified_ms }) => {
                *data = bytes;
                *last_modified_ms = now_ms();
            }
            Some(OpfsNode::Dir(_)) => {
                return Err(StorageError::InvalidStateError(format!("'{name}' is a directory")));
            }
            None => return Err(StorageError::NotFoundError(format!("file '{name}' not found"))),
        }
        Self::persist_origin(&st, origin)
    }

    /// Writes `chunk` at byte `offset` (zero-filling gaps if `offset > len`), supporting `SyncAccessHandle`.
    pub fn write_at(
        &self,
        origin: &str,
        path: &[String],
        offset: usize,
        chunk: &[u8],
    ) -> Result<usize, StorageError> {
        let Some((name, parent)) = path.split_last() else {
            return Err(StorageError::InvalidStateError("cannot write root directory".into()));
        };
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get_mut(origin).unwrap();
        let map = Self::dir_mut(root, parent)?;
        match map.get_mut(name) {
            Some(OpfsNode::File { data, last_modified_ms }) => {
                let end = offset.saturating_add(chunk.len());
                if end > data.len() {
                    data.resize(end, 0);
                }
                data[offset..end].copy_from_slice(chunk);
                *last_modified_ms = now_ms();
            }
            Some(OpfsNode::Dir(_)) => {
                return Err(StorageError::InvalidStateError(format!("'{name}' is a directory")));
            }
            None => return Err(StorageError::NotFoundError(format!("file '{name}' not found"))),
        }
        Self::persist_origin(&st, origin)?;
        Ok(chunk.len())
    }

    /// Truncates (or zero-extends) a file to `new_size` bytes.
    pub fn truncate(
        &self,
        origin: &str,
        path: &[String],
        new_size: usize,
    ) -> Result<(), StorageError> {
        let Some((name, parent)) = path.split_last() else {
            return Err(StorageError::InvalidStateError("cannot truncate root directory".into()));
        };
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        let root = st.origins.get_mut(origin).unwrap();
        let map = Self::dir_mut(root, parent)?;
        match map.get_mut(name) {
            Some(OpfsNode::File { data, last_modified_ms }) => {
                data.resize(new_size, 0);
                *last_modified_ms = now_ms();
            }
            Some(OpfsNode::Dir(_)) => {
                return Err(StorageError::InvalidStateError(format!("'{name}' is a directory")));
            }
            None => return Err(StorageError::NotFoundError(format!("file '{name}' not found"))),
        }
        Self::persist_origin(&st, origin)
    }

    pub fn origin_usage_bytes(&self, origin: &str) -> u64 {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::ensure_loaded(&mut st, origin);
        st.origins.get(origin).map(OpfsNode::approx_bytes).unwrap_or(0)
    }

    pub fn clear_origin(&self, origin: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.origins.remove(origin);
        if let Some(ref root) = st.root_dir {
            let dir = root.join("opfs").join(origin_dir_name(origin));
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn encode_node(node: &OpfsNode, w: &mut BinWriter) {
    match node {
        OpfsNode::File { data, last_modified_ms } => {
            w.u8(1);
            w.u64(*last_modified_ms);
            w.bytes(data);
        }
        OpfsNode::Dir(children) => {
            w.u8(2);
            w.u32(children.len() as u32);
            for (name, child) in children {
                w.str(name);
                encode_node(child, w);
            }
        }
    }
}

fn decode_node(r: &mut BinReader<'_>) -> Result<OpfsNode, StorageError> {
    match r.u8()? {
        1 => {
            let last_modified_ms = r.u64()?;
            let data = r.bytes()?.to_vec();
            Ok(OpfsNode::File { data, last_modified_ms })
        }
        2 => {
            let count = r.u32()? as usize;
            let mut map = BTreeMap::new();
            for _ in 0..count {
                let name = r.str()?;
                let child = decode_node(r)?;
                map.insert(name, child);
            }
            Ok(OpfsNode::Dir(map))
        }
        other => Err(StorageError::IoError(format!("corrupt OPFS node tag {other}"))),
    }
}
