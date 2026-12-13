//! W3C IndexedDB 3.0 Key model, UTF-16 spec total ordering, `KeyPath` extraction &
//! injection, `IDBKeyRange` bounds checking, and compact binary key codec.
#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::fmt;

use nirvana_workers::{CloneNode, CloneTypedArrayKind, CloneVal, SerializedRecord};

/// Structured error codes aligned with DOMException names used by IndexedDB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageError {
    DataError(String),
    ConstraintError(String),
    NotFoundError(String),
    InvalidStateError(String),
    ReadOnlyError(String),
    TransactionInactiveError(String),
    VersionError(String),
    QuotaExceededError(String),
    AbortError(String),
    IoError(String),
}

impl StorageError {
    pub fn dom_name(&self) -> &'static str {
        match self {
            Self::DataError(_) => "DataError",
            Self::ConstraintError(_) => "ConstraintError",
            Self::NotFoundError(_) => "NotFoundError",
            Self::InvalidStateError(_) => "InvalidStateError",
            Self::ReadOnlyError(_) => "ReadOnlyError",
            Self::TransactionInactiveError(_) => "TransactionInactiveError",
            Self::VersionError(_) => "VersionError",
            Self::QuotaExceededError(_) => "QuotaExceededError",
            Self::AbortError(_) => "AbortError",
            Self::IoError(_) => "UnknownError",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::DataError(s)
            | Self::ConstraintError(s)
            | Self::NotFoundError(s)
            | Self::InvalidStateError(s)
            | Self::ReadOnlyError(s)
            | Self::TransactionInactiveError(s)
            | Self::VersionError(s)
            | Self::QuotaExceededError(s)
            | Self::AbortError(s)
            | Self::IoError(s) => s,
        }
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.dom_name(), self.message())
    }
}

impl std::error::Error for StorageError {}

/// Maximum nesting depth allowed in compound array keys.
pub const MAX_KEY_DEPTH: usize = 64;

/// W3C IndexedDB Key value (strictly valid: NaN numbers/dates are rejected on construction).
#[derive(Debug, Clone)]
pub enum IdbKey {
    /// IEEE-754 finite or infinite number (`-0.0` normalized to `+0.0`; `NaN` forbidden).
    Number(f64),
    /// Milliseconds since Unix epoch (`NaN` forbidden).
    Date(f64),
    /// JavaScript string compared by UTF-16 code units per W3C IndexedDB §2.4.
    String(String),
    /// Raw byte sequence (`ArrayBuffer` / `TypedArray` / `DataView`).
    Binary(Vec<u8>),
    /// Compound array key.
    Array(Vec<IdbKey>),
}

impl IdbKey {
    pub fn number(n: f64) -> Result<Self, StorageError> {
        if n.is_nan() {
            return Err(StorageError::DataError("NaN is not a valid IndexedDB key".into()));
        }
        Ok(Self::Number(if n == 0.0 { 0.0 } else { n }))
    }

    pub fn date(ms: f64) -> Result<Self, StorageError> {
        if ms.is_nan() {
            return Err(StorageError::DataError("Invalid Date is not a valid IndexedDB key".into()));
        }
        Ok(Self::Date(if ms == 0.0 { 0.0 } else { ms }))
    }

    pub fn string(s: impl Into<String>) -> Self {
        Self::String(s.into())
    }

    pub fn binary(b: Vec<u8>) -> Self {
        Self::Binary(b)
    }

    pub fn array(items: Vec<IdbKey>) -> Result<Self, StorageError> {
        fn check_depth(k: &IdbKey, depth: usize) -> Result<(), StorageError> {
            if depth > MAX_KEY_DEPTH {
                return Err(StorageError::DataError("IndexedDB array key nesting too deep".into()));
            }
            if let IdbKey::Array(v) = k {
                for item in v {
                    check_depth(item, depth + 1)?;
                }
            }
            Ok(())
        }
        let key = Self::Array(items);
        check_depth(&key, 0)?;
        Ok(key)
    }

    /// Type precedence order per W3C IndexedDB 3.0 §2.4:
    /// `number < date < string < binary < array`.
    fn type_rank(&self) -> u8 {
        match self {
            Self::Number(_) => 0,
            Self::Date(_) => 1,
            Self::String(_) => 2,
            Self::Binary(_) => 3,
            Self::Array(_) => 4,
        }
    }

    /// Approximate in-memory / serialized byte footprint for quota accounting.
    pub fn approx_bytes(&self) -> usize {
        match self {
            Self::Number(_) | Self::Date(_) => 9,
            Self::String(s) => 5 + s.len(),
            Self::Binary(b) => 5 + b.len(),
            Self::Array(items) => 5 + items.iter().map(Self::approx_bytes).sum::<usize>(),
        }
    }

    /// Converts an `IdbKey` into a `SerializedRecord` (used for `getAllKeys`, cursor `.key`, etc.).
    pub fn to_serialized_record(&self) -> SerializedRecord {
        fn build(k: &IdbKey, nodes: &mut Vec<CloneNode>) -> CloneVal {
            match k {
                IdbKey::Number(n) => CloneVal::Number(n.to_bits()),
                IdbKey::Date(ms) => {
                    let id = nodes.len() as u32;
                    nodes.push(CloneNode::Date(ms.to_bits()));
                    CloneVal::Node(id)
                }
                IdbKey::String(s) => CloneVal::String(s.clone()),
                IdbKey::Binary(b) => {
                    let id = nodes.len() as u32;
                    nodes.push(CloneNode::ArrayBuffer(b.clone()));
                    CloneVal::Node(id)
                }
                IdbKey::Array(items) => {
                    let id = nodes.len() as u32;
                    nodes.push(CloneNode::Array {
                        length: items.len() as u32,
                        elements: Vec::new(),
                        props: Vec::new(),
                    });
                    let elements = items
                        .iter()
                        .enumerate()
                        .map(|(i, it)| (i as u32, build(it, nodes)))
                        .collect();
                    nodes[id as usize] = CloneNode::Array {
                        length: items.len() as u32,
                        elements,
                        props: Vec::new(),
                    };
                    CloneVal::Node(id)
                }
            }
        }
        let mut nodes = Vec::new();
        let root = build(self, &mut nodes);
        SerializedRecord { root, nodes, transferred_ports: Vec::new() }
    }

    /// Converts a `SerializedRecord` value into an `IdbKey` per W3C §5.1 "convert a value to a key".
    pub fn from_serialized(rec: &SerializedRecord) -> Result<Self, StorageError> {
        from_clone_val(&rec.root, &rec.nodes, 0)
    }

    /// Encodes this key into a self-delimiting binary representation.
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Number(n) => {
                out.push(0x01);
                out.extend_from_slice(&n.to_le_bytes());
            }
            Self::Date(ms) => {
                out.push(0x02);
                out.extend_from_slice(&ms.to_le_bytes());
            }
            Self::String(s) => {
                out.push(0x03);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Self::Binary(b) => {
                out.push(0x04);
                out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                out.extend_from_slice(b);
            }
            Self::Array(items) => {
                out.push(0x05);
                out.extend_from_slice(&(items.len() as u32).to_le_bytes());
                for item in items {
                    item.encode(out);
                }
            }
        }
    }

    /// Decodes a key from `buf` starting at `*pos`.
    pub fn decode(buf: &[u8], pos: &mut usize) -> Result<Self, StorageError> {
        Self::decode_depth(buf, pos, 0)
    }

    fn decode_depth(buf: &[u8], pos: &mut usize, depth: usize) -> Result<Self, StorageError> {
        if depth > MAX_KEY_DEPTH {
            return Err(StorageError::DataError("corrupt key: depth exceeded".into()));
        }
        let tag = *buf.get(*pos).ok_or_else(|| StorageError::DataError("truncated key tag".into()))?;
        *pos += 1;
        match tag {
            0x01 => {
                let b = read_slice(buf, pos, 8)?;
                let n = f64::from_le_bytes(b.try_into().unwrap());
                Self::number(n)
            }
            0x02 => {
                let b = read_slice(buf, pos, 8)?;
                let ms = f64::from_le_bytes(b.try_into().unwrap());
                Self::date(ms)
            }
            0x03 => {
                let len = read_u32(buf, pos)? as usize;
                let b = read_slice(buf, pos, len)?;
                let s = std::str::from_utf8(b)
                    .map_err(|_| StorageError::DataError("invalid utf-8 in key".into()))?;
                Ok(Self::String(s.to_string()))
            }
            0x04 => {
                let len = read_u32(buf, pos)? as usize;
                let b = read_slice(buf, pos, len)?;
                Ok(Self::Binary(b.to_vec()))
            }
            0x05 => {
                let count = read_u32(buf, pos)? as usize;
                if count > 100_000 {
                    return Err(StorageError::DataError("corrupt key array length".into()));
                }
                let mut items = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    items.push(Self::decode_depth(buf, pos, depth + 1)?);
                }
                Ok(Self::Array(items))
            }
            other => Err(StorageError::DataError(format!("unknown key tag 0x{other:02X}"))),
        }
    }
}

fn read_slice<'a>(buf: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], StorageError> {
    let end = pos.checked_add(len).ok_or_else(|| StorageError::DataError("key offset overflow".into()))?;
    if end > buf.len() {
        return Err(StorageError::DataError("truncated key payload".into()));
    }
    let slice = &buf[*pos..end];
    *pos = end;
    Ok(slice)
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Result<u32, StorageError> {
    let b = read_slice(buf, pos, 4)?;
    Ok(u32::from_le_bytes(b.try_into().unwrap()))
}

fn cmp_utf16(a: &str, b: &str) -> Ordering {
    let mut ia = a.encode_utf16();
    let mut ib = b.encode_utf16();
    loop {
        match (ia.next(), ib.next()) {
            (Some(ca), Some(cb)) => match ca.cmp(&cb) {
                Ordering::Equal => continue,
                ord => return ord,
            },
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

fn cmp_f64_non_nan(a: f64, b: f64) -> Ordering {
    if a < b {
        Ordering::Less
    } else if a > b {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

impl PartialEq for IdbKey {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for IdbKey {}

impl PartialOrd for IdbKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for IdbKey {
    fn cmp(&self, other: &Self) -> Ordering {
        let ra = self.type_rank();
        let rb = other.type_rank();
        if ra != rb {
            return ra.cmp(&rb);
        }
        match (self, other) {
            (Self::Number(a), Self::Number(b)) | (Self::Date(a), Self::Date(b)) => {
                cmp_f64_non_nan(*a, *b)
            }
            (Self::String(a), Self::String(b)) => cmp_utf16(a, b),
            (Self::Binary(a), Self::Binary(b)) => a.cmp(b),
            (Self::Array(a), Self::Array(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    let o = x.cmp(y);
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                a.len().cmp(&b.len())
            }
            _ => unreachable!("same type_rank guarantees matching variants"),
        }
    }
}

fn typed_array_elem_bytes(kind: CloneTypedArrayKind) -> usize {
    match kind {
        CloneTypedArrayKind::Int8 | CloneTypedArrayKind::Uint8 | CloneTypedArrayKind::Uint8Clamped => 1,
        CloneTypedArrayKind::Int16 | CloneTypedArrayKind::Uint16 => 2,
        CloneTypedArrayKind::Int32 | CloneTypedArrayKind::Uint32 | CloneTypedArrayKind::Float32 => 4,
        CloneTypedArrayKind::Float64 | CloneTypedArrayKind::BigInt64 | CloneTypedArrayKind::BigUint64 => 8,
    }
}

/// Converts a `CloneVal` inside a `SerializedRecord` into a strict `IdbKey`.
pub fn from_clone_val(val: &CloneVal, nodes: &[CloneNode], depth: usize) -> Result<IdbKey, StorageError> {
    if depth > MAX_KEY_DEPTH {
        return Err(StorageError::DataError("key nesting exceeded maximum depth".into()));
    }
    match val {
        CloneVal::Number(bits) => IdbKey::number(f64::from_bits(*bits)),
        CloneVal::String(s) => Ok(IdbKey::String(s.clone())),
        CloneVal::Node(id) => match nodes.get(*id as usize) {
            Some(CloneNode::Date(bits)) => IdbKey::date(f64::from_bits(*bits)),
            Some(CloneNode::ArrayBuffer(bytes)) => Ok(IdbKey::Binary(bytes.clone())),
            Some(CloneNode::TypedArray { kind, buffer_node, byte_offset, length }) => {
                let Some(CloneNode::ArrayBuffer(buf)) = nodes.get(*buffer_node as usize) else {
                    return Err(StorageError::DataError("buffer view points to invalid buffer".into()));
                };
                let start = (*byte_offset as usize).min(buf.len());
                let byte_len = (*length as usize).saturating_mul(typed_array_elem_bytes(*kind));
                let end = start.saturating_add(byte_len).min(buf.len());
                Ok(IdbKey::Binary(buf[start..end].to_vec()))
            }
            Some(CloneNode::DataView { buffer_node, byte_offset, byte_length }) => {
                let Some(CloneNode::ArrayBuffer(buf)) = nodes.get(*buffer_node as usize) else {
                    return Err(StorageError::DataError("buffer view points to invalid buffer".into()));
                };
                let start = (*byte_offset as usize).min(buf.len());
                let end = start.saturating_add(*byte_length as usize).min(buf.len());
                Ok(IdbKey::Binary(buf[start..end].to_vec()))
            }
            Some(CloneNode::Array { length, elements, .. }) => {
                // Sparse arrays are invalid IndexedDB keys per W3C §5.1.
                if elements.len() != *length as usize {
                    return Err(StorageError::DataError("sparse array is not a valid IndexedDB key".into()));
                }
                let mut out = Vec::with_capacity(elements.len());
                for (expected_idx, (idx, item)) in elements.iter().enumerate() {
                    if *idx as usize != expected_idx {
                        return Err(StorageError::DataError("sparse array is not a valid IndexedDB key".into()));
                    }
                    out.push(from_clone_val(item, nodes, depth + 1)?);
                }
                Ok(IdbKey::Array(out))
            }
            _ => Err(StorageError::DataError("value is not a valid IndexedDB key".into())),
        },
        _ => Err(StorageError::DataError("value is not a valid IndexedDB key".into())),
    }
}

/// W3C IndexedDB KeyPath: either a single dot-delimited identifier path (`"a.b.c"` or `""`)
/// or a sequence of key paths for compound keys (`["tenantId", "userId"]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyPath {
    Single(String),
    Multi(Vec<String>),
}

impl KeyPath {
    /// Validates a keyPath string per W3C IndexedDB §2.5 ("valid key path").
    pub fn validate_single(path: &str) -> Result<(), StorageError> {
        if path.is_empty() {
            return Ok(());
        }
        for seg in path.split('.') {
            if seg.is_empty() {
                return Err(StorageError::DataError(format!("invalid keyPath '{path}'")));
            }
            let mut chars = seg.chars();
            let first = chars.next().unwrap();
            if !(first.is_alphabetic() || first == '_' || first == '$') {
                return Err(StorageError::DataError(format!(
                    "invalid identifier segment '{seg}' in keyPath '{path}'"
                )));
            }
            if !chars.all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                return Err(StorageError::DataError(format!(
                    "invalid identifier segment '{seg}' in keyPath '{path}'"
                )));
            }
        }
        Ok(())
    }

    pub fn single(path: impl Into<String>) -> Result<Self, StorageError> {
        let p = path.into();
        Self::validate_single(&p)?;
        Ok(Self::Single(p))
    }

    pub fn multi(paths: Vec<String>) -> Result<Self, StorageError> {
        if paths.is_empty() {
            return Err(StorageError::DataError("sequence keyPath cannot be empty".into()));
        }
        for p in &paths {
            Self::validate_single(p)?;
        }
        Ok(Self::Multi(paths))
    }

    /// Evaluates a single dot-path against a `SerializedRecord`. Returns `None` if any step is missing.
    fn eval_single<'a>(rec: &'a SerializedRecord, path: &str) -> Option<&'a CloneVal> {
        if path.is_empty() {
            return Some(&rec.root);
        }
        let mut cur = &rec.root;
        for seg in path.split('.') {
            match cur {
                CloneVal::Node(id) => match rec.nodes.get(*id as usize)? {
                    CloneNode::Object(props) => {
                        cur = props.iter().find(|(k, _)| k == seg).map(|(_, v)| v)?;
                    }
                    CloneNode::Array { elements, props, .. } => {
                        if let Ok(idx) = seg.parse::<u32>() {
                            cur = elements.iter().find(|(i, _)| *i == idx).map(|(_, v)| v)?;
                        } else {
                            cur = props.iter().find(|(k, _)| k == seg).map(|(_, v)| v)?;
                        }
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
        Some(cur)
    }

    /// Evaluates a single dot-path returning an `IdbKey` (including `.length` on String/Array).
    fn eval_single_key(rec: &SerializedRecord, path: &str) -> Option<Result<IdbKey, StorageError>> {
        if path.is_empty() {
            return Some(IdbKey::from_serialized(rec));
        }
        let parts: Vec<&str> = path.split('.').collect();
        let mut cur = &rec.root;
        for (i, &seg) in parts.iter().enumerate() {
            let is_last = i + 1 == parts.len();
            match cur {
                CloneVal::String(s) if is_last && seg == "length" => {
                    return Some(Ok(IdbKey::Number(s.encode_utf16().count() as f64)));
                }
                CloneVal::Node(id) => match rec.nodes.get(*id as usize)? {
                    CloneNode::Object(props) => {
                        cur = props.iter().find(|(k, _)| k == seg).map(|(_, v)| v)?;
                    }
                    CloneNode::Array { length, elements, props } => {
                        if is_last && seg == "length" {
                            return Some(Ok(IdbKey::Number(*length as f64)));
                        }
                        if let Ok(idx) = seg.parse::<u32>() {
                            cur = elements.iter().find(|(i, _)| *i == idx).map(|(_, v)| v)?;
                        } else {
                            cur = props.iter().find(|(k, _)| k == seg).map(|(_, v)| v)?;
                        }
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
        Some(from_clone_val(cur, &rec.nodes, 0))
    }

    /// Extracts an `IdbKey` from `rec` per W3C §5.2 "extract a key from a value using a key path".
    /// Returns `Ok(None)` when the path does not resolve (or is undefined); returns `Err` when
    /// the resolved value is present but invalid as a key.
    pub fn extract_key(&self, rec: &SerializedRecord) -> Result<Option<IdbKey>, StorageError> {
        match self {
            Self::Single(p) => match Self::eval_single_key(rec, p) {
                None => Ok(None),
                Some(Ok(k)) => Ok(Some(k)),
                Some(Err(e)) => Err(e),
            },
            Self::Multi(paths) => {
                let mut keys = Vec::with_capacity(paths.len());
                for p in paths {
                    match Self::eval_single_key(rec, p) {
                        None => return Ok(None),
                        Some(Ok(k)) => keys.push(k),
                        Some(Err(e)) => return Err(e),
                    }
                }
                Ok(Some(IdbKey::Array(keys)))
            }
        }
    }

    /// Extracts keys for a `multiEntry` index: if the evaluated value is an array,
    /// extracts every valid element key (deduplicated per W3C §5.2); otherwise returns 0 or 1 key.
    pub fn extract_multi_entry_keys(&self, rec: &SerializedRecord) -> Vec<IdbKey> {
        let Self::Single(p) = self else {
            return self.extract_key(rec).ok().flatten().into_iter().collect();
        };
        if let Some(CloneVal::Node(id)) = Self::eval_single(rec, p)
            && let Some(CloneNode::Array { elements, .. }) = rec.nodes.get(*id as usize)
        {
            let mut out: Vec<IdbKey> = Vec::new();
            for (_, item) in elements {
                if let Ok(k) = from_clone_val(item, &rec.nodes, 0)
                    && !out.contains(&k)
                {
                    out.push(k);
                }
            }
            return out;
        }
        self.extract_key(rec).ok().flatten().into_iter().collect()
    }

    /// Injects a generated key into `rec` along a single dot-path (creating intermediate plain objects
    /// per W3C §5.3 "inject a key into a value using a key path").
    pub fn inject_key(&self, rec: &mut SerializedRecord, key: &IdbKey) -> Result<(), StorageError> {
        let Self::Single(path) = self else {
            return Err(StorageError::DataError(
                "cannot inject generated key into a sequence keyPath".into(),
            ));
        };
        if path.is_empty() {
            return Err(StorageError::DataError("cannot inject key into empty keyPath".into()));
        }
        let segments: Vec<&str> = path.split('.').collect();
        let mut cur_node_id = match rec.root {
            CloneVal::Node(id) => id,
            _ => {
                return Err(StorageError::DataError(
                    "value is not an object; cannot inject autoIncrement key".into(),
                ));
            }
        };

        for &seg in &segments[..segments.len() - 1] {
            let next_id = {
                let Some(CloneNode::Object(props)) = rec.nodes.get(cur_node_id as usize) else {
                    return Err(StorageError::DataError(
                        "intermediate keyPath segment is not an object".into(),
                    ));
                };
                props.iter().find(|(k, _)| k == seg).map(|(_, v)| v.clone())
            };
            match next_id {
                Some(CloneVal::Node(nid)) => {
                    if !matches!(rec.nodes.get(nid as usize), Some(CloneNode::Object(_))) {
                        return Err(StorageError::DataError(
                            "intermediate keyPath property is not an object".into(),
                        ));
                    }
                    cur_node_id = nid;
                }
                None => {
                    let new_id = rec.nodes.len() as u32;
                    rec.nodes.push(CloneNode::Object(Vec::new()));
                    if let Some(CloneNode::Object(props)) = rec.nodes.get_mut(cur_node_id as usize) {
                        props.push((seg.to_string(), CloneVal::Node(new_id)));
                    }
                    cur_node_id = new_id;
                }
                Some(_) => {
                    return Err(StorageError::DataError(
                        "intermediate keyPath property is primitive".into(),
                    ));
                }
            }
        }

        let last = *segments.last().unwrap();
        let injected_val = match key {
            IdbKey::Number(n) => CloneVal::Number(n.to_bits()),
            IdbKey::String(s) => CloneVal::String(s.clone()),
            _ => {
                let key_rec = key.to_serialized_record();
                let base = rec.nodes.len() as u32;
                for mut node in key_rec.nodes {
                    shift_node_refs(&mut node, base);
                    rec.nodes.push(node);
                }
                shift_val_ref(key_rec.root, base)
            }
        };
        let Some(CloneNode::Object(props)) = rec.nodes.get_mut(cur_node_id as usize) else {
            return Err(StorageError::DataError("target keyPath container is not an object".into()));
        };
        if let Some((_, slot)) = props.iter_mut().find(|(k, _)| k == last) {
            *slot = injected_val;
        } else {
            props.push((last.to_string(), injected_val));
        }
        Ok(())
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Self::Single(s) => {
                out.push(0x01);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            Self::Multi(list) => {
                out.push(0x02);
                out.extend_from_slice(&(list.len() as u32).to_le_bytes());
                for s in list {
                    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                    out.extend_from_slice(s.as_bytes());
                }
            }
        }
    }

    pub fn decode(buf: &[u8], pos: &mut usize) -> Result<Self, StorageError> {
        let tag = *buf.get(*pos).ok_or_else(|| StorageError::DataError("truncated keyPath".into()))?;
        *pos += 1;
        match tag {
            0x01 => {
                let len = read_u32(buf, pos)? as usize;
                let s = std::str::from_utf8(read_slice(buf, pos, len)?)
                    .map_err(|_| StorageError::DataError("invalid utf-8 keyPath".into()))?;
                Ok(Self::Single(s.to_string()))
            }
            0x02 => {
                let count = read_u32(buf, pos)? as usize;
                let mut list = Vec::with_capacity(count.min(64));
                for _ in 0..count {
                    let len = read_u32(buf, pos)? as usize;
                    let s = std::str::from_utf8(read_slice(buf, pos, len)?)
                        .map_err(|_| StorageError::DataError("invalid utf-8 keyPath".into()))?;
                    list.push(s.to_string());
                }
                Ok(Self::Multi(list))
            }
            _ => Err(StorageError::DataError("invalid keyPath tag".into())),
        }
    }
}

fn shift_val_ref(v: CloneVal, base: u32) -> CloneVal {
    match v {
        CloneVal::Node(id) => CloneVal::Node(id + base),
        other => other,
    }
}

fn shift_node_refs(node: &mut CloneNode, base: u32) {
    match node {
        CloneNode::Array { elements, props, .. } => {
            for (_, it) in elements {
                *it = shift_val_ref(it.clone(), base);
            }
            for (_, v) in props {
                *v = shift_val_ref(v.clone(), base);
            }
        }
        CloneNode::Object(props) => {
            for (_, v) in props {
                *v = shift_val_ref(v.clone(), base);
            }
        }
        _ => {}
    }
}

/// W3C `IDBKeyRange` — closed/open continuous range over `IdbKey`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdbKeyRange {
    pub lower: Option<IdbKey>,
    pub upper: Option<IdbKey>,
    pub lower_open: bool,
    pub upper_open: bool,
}

impl IdbKeyRange {
    pub fn all() -> Self {
        Self { lower: None, upper: None, lower_open: false, upper_open: false }
    }

    pub fn only(key: IdbKey) -> Self {
        Self { lower: Some(key.clone()), upper: Some(key), lower_open: false, upper_open: false }
    }

    pub fn lower_bound(lower: IdbKey, open: bool) -> Self {
        Self { lower: Some(lower), upper: None, lower_open: open, upper_open: false }
    }

    pub fn upper_bound(upper: IdbKey, open: bool) -> Self {
        Self { lower: None, upper: Some(upper), lower_open: false, upper_open: open }
    }

    pub fn bound(
        lower: IdbKey,
        upper: IdbKey,
        lower_open: bool,
        upper_open: bool,
    ) -> Result<Self, StorageError> {
        match lower.cmp(&upper) {
            Ordering::Greater => {
                Err(StorageError::DataError("lower bound is greater than upper bound".into()))
            }
            Ordering::Equal if lower_open || upper_open => Err(StorageError::DataError(
                "lower and upper bounds are equal with an open bound".into(),
            )),
            _ => Ok(Self { lower: Some(lower), upper: Some(upper), lower_open, upper_open }),
        }
    }

    /// Returns `true` iff `key` falls inside this key range per W3C §2.4.
    pub fn includes(&self, key: &IdbKey) -> bool {
        if let Some(lo) = &self.lower {
            match key.cmp(lo) {
                Ordering::Less => return false,
                Ordering::Equal if self.lower_open => return false,
                _ => {}
            }
        }
        if let Some(hi) = &self.upper {
            match key.cmp(hi) {
                Ordering::Greater => return false,
                Ordering::Equal if self.upper_open => return false,
                _ => {}
            }
        }
        true
    }
}
