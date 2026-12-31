//! HTML §2.7.3 Structured Clone Algorithm (`StructuredSerializeInternal` /
//! `StructuredDeserialize`) + compact binary wire codec for cross-thread, IndexedDB,
//! Service Worker, and multi-process IPC message passing.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Supports:
//! - Primitives: `undefined`, `null`, `boolean`, `number` (exact IEEE-754 bits incl. `-0`, `NaN`),
//!   `BigInt`, `string`
//! - Cyclic object graphs (memoized by `ObjRef` -> `NodeId` on serialize, pre-allocated on deserialize)
//! - Plain `Object`, `Array`, `Date`, `RegExp`, `Map`, `Set`, `Error`
//! - `ArrayBuffer` (deep copy AND zero-copy transfer list with sender detachment)
//! - All 11 `TypedArray` views + `DataView` (preserving `byteOffset` & `byteLength`)
//! - `MessagePort` transfer handles
//! - Spec-compliant `DataCloneError` on non-cloneable values (functions, symbols, detached buffers).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use priti12::bigint::BigInt;
use priti12::typed_array::{detach_array_buffer, new_array_buffer, read_array_buffer};
use priti12::{ObjRef, Value, Vm};

/// Safety limits guarding untrusted page graphs against DoS/OOM.
pub const MAX_CLONE_NODES: usize = 100_000;
pub const MAX_CLONE_DEPTH: usize = 256;
pub const MAX_CLONE_BYTES: usize = 64 * 1024 * 1024;

/// Error raised when a JS value cannot be structured-cloned (`DOMException: DataCloneError`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataCloneError(pub String);

impl fmt::Display for DataCloneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DataCloneError: {}", self.0)
    }
}

impl std::error::Error for DataCloneError {}

/// Opaque cross-thread identifier for an entangled `MessagePort`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct PortId(pub u64);

/// TypedArray element kind tag for wire serialization.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum CloneTypedArrayKind {
    Int8 = 1,
    Uint8 = 2,
    Uint8Clamped = 3,
    Int16 = 4,
    Uint16 = 5,
    Int32 = 6,
    Uint32 = 7,
    Float32 = 8,
    Float64 = 9,
    BigInt64 = 10,
    BigUint64 = 11,
}

impl CloneTypedArrayKind {
    pub fn ctor_name(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
            Self::BigInt64 => "BigInt64Array",
            Self::BigUint64 => "BigUint64Array",
        }
    }

    pub fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::Int8),
            2 => Some(Self::Uint8),
            3 => Some(Self::Uint8Clamped),
            4 => Some(Self::Int16),
            5 => Some(Self::Uint16),
            6 => Some(Self::Int32),
            7 => Some(Self::Uint32),
            8 => Some(Self::Float32),
            9 => Some(Self::Float64),
            10 => Some(Self::BigInt64),
            11 => Some(Self::BigUint64),
            _ => None,
        }
    }

    pub fn from_ctor_name(name: &str) -> Option<Self> {
        match name {
            "Int8Array" => Some(Self::Int8),
            "Uint8Array" => Some(Self::Uint8),
            "Uint8ClampedArray" => Some(Self::Uint8Clamped),
            "Int16Array" => Some(Self::Int16),
            "Uint16Array" => Some(Self::Uint16),
            "Int32Array" => Some(Self::Int32),
            "Uint32Array" => Some(Self::Uint32),
            "Float32Array" => Some(Self::Float32),
            "Float64Array" => Some(Self::Float64),
            "BigInt64Array" => Some(Self::BigInt64),
            "BigUint64Array" => Some(Self::BigUint64),
            _ => None,
        }
    }
}

/// Thread-safe (`Send + Sync`) structured-clone value reference.
#[derive(Clone, Debug, PartialEq)]
pub enum CloneVal {
    Undefined,
    Null,
    Bool(bool),
    /// IEEE-754 bit pattern (preserves `-0.0` and `NaN` payloads cleanly).
    Number(u64),
    BigInt(String),
    String(String),
    /// Reference to `nodes[id]` in [`SerializedRecord::nodes`].
    Node(u32),
}

/// Thread-safe (`Send + Sync`) serialized object node inside [`SerializedRecord`].
#[derive(Clone, Debug, PartialEq)]
pub enum CloneNode {
    Object(Vec<(String, CloneVal)>),
    Array {
        length: u32,
        elements: Vec<(u32, CloneVal)>,
        props: Vec<(String, CloneVal)>,
    },
    Date(u64),
    RegExp {
        source: String,
        flags: String,
    },
    Map(Vec<(CloneVal, CloneVal)>),
    Set(Vec<CloneVal>),
    Error {
        name: String,
        message: String,
        stack: Option<String>,
        /// A `DOMException` (WebIDL §3.14.1 makes it serializable): it is rebuilt with the
        /// receiving realm's `DOMException`, keeping its name and so its `code`.
        dom_exception: bool,
    },
    ArrayBuffer(Vec<u8>),
    /// A `SharedArrayBuffer`: the receiver gets the same memory, not a copy.
    SharedBuffer {
        memory: priti12::SharedMemory,
        max_byte_length: Option<usize>,
    },
    TypedArray {
        kind: CloneTypedArrayKind,
        buffer_node: u32,
        byte_offset: u32,
        length: u32,
    },
    DataView {
        buffer_node: u32,
        byte_offset: u32,
        byte_length: u32,
    },
    MessagePort(PortId),
    /// A serializable platform object (the geometry interfaces: `DOMPoint`,
    /// `DOMRect`, `DOMQuad`, `DOMMatrix` and their read-only bases), kept as its
    /// interface name and the numbers that make up its state.
    Platform {
        interface: String,
        numbers: Vec<f64>,
    },
}

/// The error names a clone keeps (HTML §2.7.3); any other becomes "Error".
const BUILTIN_ERROR_NAMES: &[&str] =
    &["Error", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError", "URIError"];

/// Interfaces whose objects serialize through the realm's platform hook.
const PLATFORM_INTERFACES: &[&str] = &[
    "DOMPointReadOnly",
    "DOMPoint",
    "DOMRectReadOnly",
    "DOMRect",
    "DOMQuad",
    "DOMMatrixReadOnly",
    "DOMMatrix",
];

/// Platform interfaces that are not serializable: cloning one throws a
/// `DataCloneError` once the realm's hook confirms the object is branded.
const UNSERIALIZABLE_PLATFORM_INTERFACES: &[&str] = &["DOMRectList"];

/// Most numbers one platform object may carry (a matrix: flag plus 16).
const MAX_PLATFORM_NUMBERS: usize = 32;

/// Wire tag of a `SharedArrayBuffer`, which storage and IPC refuse.
const SHARED_BUFFER_TAG: u8 = 255;

/// Complete, self-contained, `Send`-safe structured-clone payload (root + object graph + transferred ports).
#[derive(Clone, Debug, PartialEq)]
pub struct SerializedRecord {
    pub root: CloneVal,
    pub nodes: Vec<CloneNode>,
    pub transferred_ports: Vec<PortId>,
}

impl SerializedRecord {
    /// Whether the message carries a `SharedArrayBuffer`, which only a cross-origin
    /// isolated page may hand to another agent.
    pub fn has_shared_memory(&self) -> bool {
        self.nodes.iter().any(|n| matches!(n, CloneNode::SharedBuffer { .. }))
    }

    pub fn undefined() -> Self {
        Self { root: CloneVal::Undefined, nodes: Vec::new(), transferred_ports: Vec::new() }
    }

    pub fn from_string(s: impl Into<String>) -> Self {
        Self { root: CloneVal::String(s.into()), nodes: Vec::new(), transferred_ports: Vec::new() }
    }

    /// Encodes this [`SerializedRecord`] into a compact little-endian binary wire format
    /// (shared by Web Workers, IndexedDB, Service Workers, and multi-process IPC).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.nodes.len() * 16);
        out.extend_from_slice(b"NSC1"); // Nirvana Structured Clone v1
        put_u32(&mut out, self.nodes.len() as u32);
        put_u32(&mut out, self.transferred_ports.len() as u32);
        for p in &self.transferred_ports {
            put_u64(&mut out, p.0);
        }
        encode_val(&mut out, &self.root);
        for node in &self.nodes {
            encode_node(&mut out, node);
        }
        out
    }

    /// Decodes a [`SerializedRecord`] previously written by [`Self::to_bytes`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DataCloneError> {
        if bytes.len() < 12 || &bytes[0..4] != b"NSC1" {
            return Err(DataCloneError("invalid structured clone header".into()));
        }
        let mut cur = 4usize;
        let node_count = get_u32(bytes, &mut cur)? as usize;
        if node_count > MAX_CLONE_NODES {
            return Err(DataCloneError("structured clone node count exceeds limit".into()));
        }
        let port_count = get_u32(bytes, &mut cur)? as usize;
        if port_count > 10_000 {
            return Err(DataCloneError("too many transferred ports".into()));
        }
        let mut transferred_ports = Vec::with_capacity(port_count);
        for _ in 0..port_count {
            transferred_ports.push(PortId(get_u64(bytes, &mut cur)?));
        }
        let root = decode_val(bytes, &mut cur)?;
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            nodes.push(decode_node(bytes, &mut cur)?);
        }
        Ok(Self { root, nodes, transferred_ports })
    }
}

// ---------------------------------------------------------------------------
// JS Vm <-> SerializedRecord (HTML §2.7.3 StructuredSerialize / StructuredDeserialize)

/// Serializes a JS `Value` from `vm` into a `Send`-safe [`SerializedRecord`], honoring
/// `transfer_list` (`ArrayBuffer` detachment & `MessagePort` transfer).
/// Whether `obj` has the realm's `DOMException.prototype` on its prototype chain.
fn is_dom_exception(vm: &mut Vm, obj: ObjRef) -> bool {
    let g = Value::Object(vm.global);
    let Ok(ctor) = vm.get(&g, "DOMException") else {
        return false;
    };
    if !vm.is_callable(&ctor) {
        return false;
    }
    let Ok(Value::Object(proto)) = vm.get(&ctor, "prototype") else {
        return false;
    };
    let mut cur = obj;
    for _ in 0..64 {
        match vm.get_proto_of(cur) {
            Ok(Some(p)) if p == proto => return true,
            Ok(Some(p)) => cur = p,
            _ => return false,
        }
    }
    false
}

pub fn structured_serialize(
    vm: &mut Vm,
    val: &Value,
    transfer_list: &[Value],
) -> Result<SerializedRecord, DataCloneError> {
    let mut transfer_buffers: HashSet<ObjRef> = HashSet::new();
    let mut transferred_ports: Vec<PortId> = Vec::new();
    let mut seen_transfers: HashSet<ObjRef> = HashSet::new();

    for t in transfer_list {
        let Some(obj) = t.as_object() else {
            return Err(DataCloneError("transfer list item is not transferable".into()));
        };
        if !seen_transfers.insert(obj) {
            return Err(DataCloneError("duplicate entry in transfer list".into()));
        }
        if read_array_buffer(vm, obj).is_some() {
            transfer_buffers.insert(obj);
        } else if let Ok(Value::Number(pid)) = vm.get(t, "__nirvanaPortId")
            && pid >= 0.0
            && pid.is_finite()
        {
            transferred_ports.push(PortId(pid as u64));
        } else {
            return Err(DataCloneError("value in transfer list is not transferable or already detached".into()));
        }
    }

    let (root, nodes) = {
        let mut ctx = SerCtx {
            memo: HashMap::new(),
            nodes: Vec::new(),
            total_bytes: 0,
            transfer_buffers: &transfer_buffers,
            transferred_ports: &mut transferred_ports,
        };
        let root = ctx.ser_val(vm, val, 0)?;
        (root, ctx.nodes)
    };

    // Spec §2.7.3: detach transferred ArrayBuffers only AFTER full serialization succeeds.
    for buf_ref in transfer_buffers {
        detach_array_buffer(vm, buf_ref);
    }

    Ok(SerializedRecord { root, nodes, transferred_ports })
}

struct SerCtx<'a> {
    memo: HashMap<ObjRef, u32>,
    nodes: Vec<CloneNode>,
    total_bytes: usize,
    transfer_buffers: &'a HashSet<ObjRef>,
    transferred_ports: &'a mut Vec<PortId>,
}

impl<'a> SerCtx<'a> {
    fn reserve_node(&mut self, obj: ObjRef) -> Result<u32, DataCloneError> {
        if self.nodes.len() >= MAX_CLONE_NODES {
            return Err(DataCloneError("object graph exceeds maximum structured clone size".into()));
        }
        let id = self.nodes.len() as u32;
        self.nodes.push(CloneNode::Object(Vec::new()));
        self.memo.insert(obj, id);
        Ok(id)
    }

    fn charge_bytes(&mut self, n: usize) -> Result<(), DataCloneError> {
        self.total_bytes = self.total_bytes.saturating_add(n);
        if self.total_bytes > MAX_CLONE_BYTES {
            return Err(DataCloneError("structured clone byte budget exceeded".into()));
        }
        Ok(())
    }

    fn ser_val(&mut self, vm: &mut Vm, val: &Value, depth: usize) -> Result<CloneVal, DataCloneError> {
        if depth > MAX_CLONE_DEPTH {
            return Err(DataCloneError("maximum structured clone recursion depth exceeded".into()));
        }
        match val {
            Value::Undefined | Value::Empty => Ok(CloneVal::Undefined),
            Value::Null => Ok(CloneVal::Null),
            Value::Bool(b) => Ok(CloneVal::Bool(*b)),
            Value::Number(n) => Ok(CloneVal::Number(n.to_bits())),
            Value::BigInt(b) => Ok(CloneVal::BigInt(b.to_radix_string(10))),
            Value::String(s) => {
                self.charge_bytes(s.len())?;
                Ok(CloneVal::String(s.to_string()))
            }
            Value::Symbol(_) => Err(DataCloneError("Symbol values cannot be cloned".into())),
            Value::Object(obj) => {
                if let Some(&existing) = self.memo.get(obj) {
                    return Ok(CloneVal::Node(existing));
                }
                if vm.is_callable(val) {
                    return Err(DataCloneError("Function objects cannot be cloned".into()));
                }

                // 1. MessagePort
                if let Ok(Value::Number(pid)) = vm.get(val, "__nirvanaPortId")
                    && pid >= 0.0
                    && pid.is_finite()
                {
                    let port_id = PortId(pid as u64);
                    if !self.transferred_ports.contains(&port_id) {
                        return Err(DataCloneError(
                            "MessagePort must be included in the transfer list to be cloned".into(),
                        ));
                    }
                    let id = self.reserve_node(*obj)?;
                    self.nodes[id as usize] = CloneNode::MessagePort(port_id);
                    return Ok(CloneVal::Node(id));
                }

                // 2. ArrayBuffer
                if let Some(memory) = vm.shared_memory(val) {
                    let max_byte_length = vm.buffer_max_byte_length(val);
                    let id = self.reserve_node(*obj)?;
                    self.nodes[id as usize] = CloneNode::SharedBuffer { memory, max_byte_length };
                    return Ok(CloneVal::Node(id));
                }
                if let Some(raw_bytes) = read_array_buffer(vm, *obj) {
                    let bytes = raw_bytes.to_vec();
                    self.charge_bytes(bytes.len())?;
                    let _ = self.transfer_buffers.contains(obj);
                    let id = self.reserve_node(*obj)?;
                    self.nodes[id as usize] = CloneNode::ArrayBuffer(bytes);
                    return Ok(CloneVal::Node(id));
                }

                // Inspect constructor / tag via safe JS introspection.
                let tag = object_tag(vm, val);

                // 3. TypedArray / DataView
                if tag == "[object DataView]" {
                    let buf_v = vm.get(val, "buffer").unwrap_or(Value::Undefined);
                    let off = vm.get(val, "byteOffset").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as u32;
                    let len = vm.get(val, "byteLength").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as u32;
                    let id = self.reserve_node(*obj)?;
                    let CloneVal::Node(buf_node) = self.ser_val(vm, &buf_v, depth + 1)? else {
                        return Err(DataCloneError("DataView backing buffer could not be cloned".into()));
                    };
                    self.nodes[id as usize] = CloneNode::DataView {
                        buffer_node: buf_node,
                        byte_offset: off,
                        byte_length: len,
                    };
                    return Ok(CloneVal::Node(id));
                }
                if let Some(ctor_name) = tag.strip_prefix("[object ").and_then(|s| s.strip_suffix(']'))
                    && let Some(ta_kind) = CloneTypedArrayKind::from_ctor_name(ctor_name)
                {
                    let buf_v = vm.get(val, "buffer").unwrap_or(Value::Undefined);
                    let off = vm.get(val, "byteOffset").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as u32;
                    let len = vm.get(val, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as u32;
                    let id = self.reserve_node(*obj)?;
                    let CloneVal::Node(buf_node) = self.ser_val(vm, &buf_v, depth + 1)? else {
                        return Err(DataCloneError("TypedArray backing buffer could not be cloned".into()));
                    };
                    self.nodes[id as usize] = CloneNode::TypedArray {
                        kind: ta_kind,
                        buffer_node: buf_node,
                        byte_offset: off,
                        length: len,
                    };
                    return Ok(CloneVal::Node(id));
                }

                // 4. Date
                if tag == "[object Date]" {
                    let ms = call_method0(vm, val, "getTime")
                        .and_then(|v| vm.to_number(&v).ok())
                        .unwrap_or(f64::NAN);
                    let id = self.reserve_node(*obj)?;
                    self.nodes[id as usize] = CloneNode::Date(ms.to_bits());
                    return Ok(CloneVal::Node(id));
                }

                // 5. RegExp
                if tag == "[object RegExp]" {
                    let source = vm.get(val, "source").ok().and_then(|v| vm.to_string(&v).ok()).map(|s| s.to_string()).unwrap_or_default();
                    let flags = vm.get(val, "flags").ok().and_then(|v| vm.to_string(&v).ok()).map(|s| s.to_string()).unwrap_or_default();
                    let id = self.reserve_node(*obj)?;
                    self.nodes[id as usize] = CloneNode::RegExp { source, flags };
                    return Ok(CloneVal::Node(id));
                }

                // 6. Map
                if tag == "[object Map]" {
                    let id = self.reserve_node(*obj)?;
                    let entries = collect_array_from(vm, val)?;
                    let mut out = Vec::with_capacity(entries.len());
                    for pair in entries {
                        let k = vm.get(&pair, "0").unwrap_or(Value::Undefined);
                        let v = vm.get(&pair, "1").unwrap_or(Value::Undefined);
                        let sk = self.ser_val(vm, &k, depth + 1)?;
                        let sv = self.ser_val(vm, &v, depth + 1)?;
                        out.push((sk, sv));
                    }
                    self.nodes[id as usize] = CloneNode::Map(out);
                    return Ok(CloneVal::Node(id));
                }

                // 7. Set
                if tag == "[object Set]" {
                    let id = self.reserve_node(*obj)?;
                    let items = collect_array_from(vm, val)?;
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        out.push(self.ser_val(vm, &item, depth + 1)?);
                    }
                    self.nodes[id as usize] = CloneNode::Set(out);
                    return Ok(CloneVal::Node(id));
                }

                // 8. Error
                if tag == "[object Error]" {
                    let dom_exception = is_dom_exception(vm, *obj);
                    let name = vm.get(val, "name").ok().and_then(|v| vm.to_string(&v).ok()).map(|s| s.to_string()).unwrap_or_else(|| "Error".into());
                    // HTML §2.7.3: any name but the seven built-in ones becomes "Error".
                    let name = if dom_exception || BUILTIN_ERROR_NAMES.contains(&name.as_str()) { name } else { "Error".into() };
                    let message = vm.get(val, "message").ok().and_then(|v| vm.to_string(&v).ok()).map(|s| s.to_string()).unwrap_or_default();
                    let stack = vm.get(val, "stack").ok().and_then(|v| (!v.is_undefined()).then(|| vm.to_string(&v).ok()).flatten()).map(|s| s.to_string());
                    let id = self.reserve_node(*obj)?;
                    self.nodes[id as usize] = CloneNode::Error { name, message, stack, dom_exception };
                    return Ok(CloneVal::Node(id));
                }

                // 9. Platform objects (geometry interfaces). Only objects the
                // realm's hook recognises as branded take this path; a plain
                // object that merely fakes the tag is cloned as an object.
                if let Some(iface) = tag.strip_prefix("[object ").and_then(|s| s.strip_suffix(']'))
                    && PLATFORM_INTERFACES.contains(&iface)
                    && let Some((interface, numbers)) = platform_serialize(vm, val)
                {
                    let id = self.reserve_node(*obj)?;
                    self.nodes[id as usize] = CloneNode::Platform { interface, numbers };
                    return Ok(CloneVal::Node(id));
                }

                if let Some(iface) = tag.strip_prefix("[object ").and_then(|s| s.strip_suffix(']'))
                    && UNSERIALIZABLE_PLATFORM_INTERFACES.contains(&iface)
                    && platform_unserializable(vm, val)
                {
                    return Err(DataCloneError(format!("{iface} object could not be cloned")));
                }

                // 10. Array
                if tag == "[object Array]" {
                    let id = self.reserve_node(*obj)?;
                    let len = vm.get(val, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as u32;
                    let keys = own_enumerable_keys(vm, val)?;
                    let mut elements = Vec::new();
                    let mut props = Vec::new();
                    for k in keys {
                        let v = vm.get(val, &k).unwrap_or(Value::Undefined);
                        let sv = self.ser_val(vm, &v, depth + 1)?;
                        if let Ok(idx) = k.parse::<u32>()
                            && idx.to_string() == k
                            && idx < len
                        {
                            elements.push((idx, sv));
                        } else {
                            props.push((k, sv));
                        }
                    }
                    self.nodes[id as usize] = CloneNode::Array { length: len, elements, props };
                    return Ok(CloneVal::Node(id));
                }

                // 10. Plain / Ordinary Object
                let id = self.reserve_node(*obj)?;
                let keys = own_enumerable_keys(vm, val)?;
                let mut pairs = Vec::with_capacity(keys.len());
                for k in keys {
                    let v = vm.get(val, &k).unwrap_or(Value::Undefined);
                    let sv = self.ser_val(vm, &v, depth + 1)?;
                    pairs.push((k, sv));
                }
                self.nodes[id as usize] = CloneNode::Object(pairs);
                Ok(CloneVal::Node(id))
            }
        }
    }
}

/// Deserializes a [`SerializedRecord`] into fresh JS objects inside `vm` (preserving cycles!).
pub fn structured_deserialize(vm: &mut Vm, record: &SerializedRecord) -> Result<Value, DataCloneError> {
    let mut created: Vec<Option<Value>> = vec![None; record.nodes.len()];

    // Pass 1: pre-allocate shell objects for every node so cyclic references resolve cleanly!
    for (i, node) in record.nodes.iter().enumerate() {
        let shell = match node {
            CloneNode::Object(_) => vm.new_object(),
            CloneNode::Array { length, .. } => {
                let arr = vm.new_array(Vec::new());
                let _ = vm.set(&arr, Rc::from("length"), Value::Number(*length as f64), false);
                arr
            }
            CloneNode::Date(bits) => {
                let g = Value::Object(vm.global);
                let ctor = vm.get(&g, "Date").unwrap_or(Value::Undefined);
                vm.construct(&ctor, &[Value::Number(f64::from_bits(*bits))])
                    .unwrap_or_else(|_| vm.new_object())
            }
            CloneNode::RegExp { source, flags } => {
                let g = Value::Object(vm.global);
                let ctor = vm.get(&g, "RegExp").unwrap_or(Value::Undefined);
                vm.construct(&ctor, &[Value::str(source), Value::str(flags)])
                    .unwrap_or_else(|_| vm.new_object())
            }
            CloneNode::Map(_) => {
                let g = Value::Object(vm.global);
                let ctor = vm.get(&g, "Map").unwrap_or(Value::Undefined);
                vm.construct(&ctor, &[]).unwrap_or_else(|_| vm.new_object())
            }
            CloneNode::Set(_) => {
                let g = Value::Object(vm.global);
                let ctor = vm.get(&g, "Set").unwrap_or(Value::Undefined);
                vm.construct(&ctor, &[]).unwrap_or_else(|_| vm.new_object())
            }
            CloneNode::Error { name, message, stack, dom_exception } => {
                let g = Value::Object(vm.global);
                let dom_ctor = if *dom_exception {
                    vm.get(&g, "DOMException").ok().filter(|c| vm.is_callable(c))
                } else {
                    None
                };
                let err = if let Some(ctor) = dom_ctor {
                    vm.construct(&ctor, &[Value::str(message), Value::str(name)]).unwrap_or_else(|_| vm.new_object())
                } else {
                    // Only a built-in error constructor: the record may come from another
                    // origin, from disk or over IPC, and `globalThis[name](message)` would
                    // otherwise build whatever global it names (`Function`, `Worker`, ...).
                    let name = if BUILTIN_ERROR_NAMES.contains(&name.as_str()) { name.as_str() } else { "Error" };
                    let ctor = vm
                        .get(&g, name)
                        .ok()
                        .filter(|c| vm.is_callable(c))
                        .unwrap_or_else(|| vm.get(&g, "Error").unwrap_or(Value::Undefined));
                    let err = vm.construct(&ctor, &[Value::str(message)]).unwrap_or_else(|_| vm.new_object());
                    let _ = vm.set(&err, Rc::from("name"), Value::str(name), false);
                    err
                };
                if let Some(st) = stack {
                    let _ = vm.set(&err, Rc::from("stack"), Value::str(st), false);
                }
                err
            }
            CloneNode::ArrayBuffer(bytes) => new_array_buffer(vm, bytes.clone()),
            CloneNode::SharedBuffer { memory, max_byte_length } => {
                vm.new_shared_array_buffer(memory.clone(), *max_byte_length)
            }
            CloneNode::TypedArray { .. } | CloneNode::DataView { .. } => {
                // Constructed in pass 2 once backing ArrayBuffers exist.
                Value::Undefined
            }
            CloneNode::Platform { interface, numbers } => platform_deserialize(vm, interface, numbers)?,
            CloneNode::MessagePort(pid) => {
                let g = Value::Object(vm.global);
                if let Ok(wrap) = vm.get(&g, "__nirvanaWrapPort")
                    && vm.is_callable(&wrap)
                    && let Ok(port_obj) = vm.call(&wrap, Value::Undefined, &[Value::Number(pid.0 as f64)])
                {
                    port_obj
                } else {
                    let o = vm.new_object();
                    let _ = vm.set(&o, Rc::from("__nirvanaPortId"), Value::Number(pid.0 as f64), false);
                    o
                }
            }
        };
        created[i] = Some(shell);
    }

    // Pass 2a: construct TypedArray & DataView wrappers over already-allocated ArrayBuffers.
    for (i, node) in record.nodes.iter().enumerate() {
        match *node {
            CloneNode::TypedArray { kind, buffer_node, byte_offset, length } => {
                let buf = created
                    .get(buffer_node as usize)
                    .and_then(|o| o.clone())
                    .ok_or_else(|| DataCloneError("missing backing buffer for TypedArray".into()))?;
                let g = Value::Object(vm.global);
                let ctor = vm.get(&g, kind.ctor_name()).unwrap_or(Value::Undefined);
                let ta = vm
                    .construct(
                        &ctor,
                        &[buf, Value::Number(byte_offset as f64), Value::Number(length as f64)],
                    )
                    .map_err(|_| DataCloneError("failed to reconstruct TypedArray".into()))?;
                created[i] = Some(ta);
            }
            CloneNode::DataView { buffer_node, byte_offset, byte_length } => {
                let buf = created
                    .get(buffer_node as usize)
                    .and_then(|o| o.clone())
                    .ok_or_else(|| DataCloneError("missing backing buffer for DataView".into()))?;
                let g = Value::Object(vm.global);
                let ctor = vm.get(&g, "DataView").unwrap_or(Value::Undefined);
                let dv = vm
                    .construct(
                        &ctor,
                        &[buf, Value::Number(byte_offset as f64), Value::Number(byte_length as f64)],
                    )
                    .map_err(|_| DataCloneError("failed to reconstruct DataView".into()))?;
                created[i] = Some(dv);
            }
            _ => {}
        }
    }

    // Pass 2b: populate Object properties, Array elements, Map entries, and Set items.
    let resolve = |cv: &CloneVal, created: &[Option<Value>]| -> Result<Value, DataCloneError> {
        match cv {
            CloneVal::Undefined => Ok(Value::Undefined),
            CloneVal::Null => Ok(Value::Null),
            CloneVal::Bool(b) => Ok(Value::Bool(*b)),
            CloneVal::Number(bits) => Ok(Value::Number(f64::from_bits(*bits))),
            CloneVal::BigInt(s) => {
                let bi = BigInt::parse_js_string(s)
                    .map_err(|_| DataCloneError("invalid BigInt in structured clone".into()))?;
                Ok(Value::BigInt(Rc::new(bi)))
            }
            CloneVal::String(s) => Ok(Value::str(s)),
            CloneVal::Node(id) => created
                .get(*id as usize)
                .and_then(|o| o.clone())
                .ok_or_else(|| DataCloneError(format!("dangling node ref {id}"))),
        }
    };

    for (i, node) in record.nodes.iter().enumerate() {
        let Some(target) = created[i].clone() else { continue };
        match node {
            CloneNode::Object(pairs) => {
                for (k, v) in pairs {
                    let jv = resolve(v, &created)?;
                    let _ = vm.set(&target, Rc::from(k.as_str()), jv, false);
                }
            }
            CloneNode::Array { elements, props, .. } => {
                for (idx, v) in elements {
                    let jv = resolve(v, &created)?;
                    let _ = vm.set(&target, Rc::from(idx.to_string()), jv, false);
                }
                for (k, v) in props {
                    let jv = resolve(v, &created)?;
                    let _ = vm.set(&target, Rc::from(k.as_str()), jv, false);
                }
            }
            CloneNode::Map(entries) => {
                let set_fn = vm.get(&target, "set").unwrap_or(Value::Undefined);
                for (k, v) in entries {
                    let jk = resolve(k, &created)?;
                    let jv = resolve(v, &created)?;
                    let _ = vm.call(&set_fn, target.clone(), &[jk, jv]);
                }
            }
            CloneNode::Set(items) => {
                let add_fn = vm.get(&target, "add").unwrap_or(Value::Undefined);
                for item in items {
                    let ji = resolve(item, &created)?;
                    let _ = vm.call(&add_fn, target.clone(), &[ji]);
                }
            }
            _ => {}
        }
    }

    resolve(&record.root, &created)
}

// ---------------------------------------------------------------------------
// Helpers for safe JS introspection

fn object_tag(vm: &mut Vm, val: &Value) -> String {
    let g = Value::Object(vm.global);
    let obj_ctor = vm.get(&g, "Object").unwrap_or(Value::Undefined);
    let proto = vm.get(&obj_ctor, "prototype").unwrap_or(Value::Undefined);
    let to_str = vm.get(&proto, "toString").unwrap_or(Value::Undefined);
    vm.call(&to_str, val.clone(), &[])
        .ok()
        .and_then(|v| vm.to_string(&v).ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "[object Object]".into())
}

/// Asks the realm's platform hook for `[interface, ...numbers]`; `None` when
/// the object is not a branded platform object or no hook is installed.
fn platform_serialize(vm: &mut Vm, val: &Value) -> Option<(String, Vec<f64>)> {
    let g = Value::Object(vm.global);
    let hook = vm.get(&g, "__nirvanaPlatformSerialize").ok()?;
    if !vm.is_callable(&hook) {
        return None;
    }
    let out = vm.call(&hook, Value::Undefined, std::slice::from_ref(val)).ok()?;
    if !matches!(out, Value::Object(_)) {
        return None;
    }
    let len = vm.get(&out, "length").ok().and_then(|v| vm.to_number(&v).ok())? as usize;
    if len == 0 || len > MAX_PLATFORM_NUMBERS + 1 {
        return None;
    }
    let first = vm.get(&out, "0").ok()?;
    let interface = vm.to_string(&first).ok()?.to_string();
    if !PLATFORM_INTERFACES.contains(&interface.as_str()) {
        return None;
    }
    let mut numbers = Vec::with_capacity(len - 1);
    for i in 1..len {
        let v = vm.get(&out, &i.to_string()).ok()?;
        numbers.push(vm.to_number(&v).ok()?);
    }
    Some((interface, numbers))
}

/// Whether the realm's hook marks `val` as a branded platform object that cannot be
/// serialized (it answers `null` rather than `undefined`).
fn platform_unserializable(vm: &mut Vm, val: &Value) -> bool {
    let g = Value::Object(vm.global);
    let Ok(hook) = vm.get(&g, "__nirvanaPlatformSerialize") else { return false };
    if !vm.is_callable(&hook) {
        return false;
    }
    matches!(vm.call(&hook, Value::Undefined, std::slice::from_ref(val)), Ok(Value::Null))
}

/// Rebuilds a platform object in the receiving realm.
fn platform_deserialize(vm: &mut Vm, interface: &str, numbers: &[f64]) -> Result<Value, DataCloneError> {
    let g = Value::Object(vm.global);
    let hook = vm.get(&g, "__nirvanaPlatformDeserialize").unwrap_or(Value::Undefined);
    if !vm.is_callable(&hook) {
        return Err(DataCloneError(format!("{interface} cannot be deserialized in this realm")));
    }
    let values: Vec<Value> = numbers.iter().map(|n| Value::Number(*n)).collect();
    let list = vm.new_array(values);
    match vm.call(&hook, Value::Undefined, &[Value::str(interface), list]) {
        Ok(obj @ Value::Object(_)) => Ok(obj),
        _ => Err(DataCloneError(format!("{interface} could not be deserialized"))),
    }
}

fn call_method0(vm: &mut Vm, obj: &Value, name: &str) -> Option<Value> {
    let f = vm.get(obj, name).ok()?;
    vm.call(&f, obj.clone(), &[]).ok()
}

fn own_enumerable_keys(vm: &mut Vm, obj: &Value) -> Result<Vec<String>, DataCloneError> {
    let g = Value::Object(vm.global);
    let obj_ctor = vm.get(&g, "Object").unwrap_or(Value::Undefined);
    let keys_fn = vm.get(&obj_ctor, "keys").unwrap_or(Value::Undefined);
    let arr = vm
        .call(&keys_fn, obj_ctor, std::slice::from_ref(obj))
        .map_err(|_| DataCloneError("failed to enumerate object keys".into()))?;
    let len = vm.get(&arr, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as usize;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let k = vm.get(&arr, &i.to_string()).unwrap_or(Value::Undefined);
        if let Ok(s) = vm.to_string(&k) {
            out.push(s.to_string());
        }
    }
    Ok(out)
}

fn collect_array_from(vm: &mut Vm, iterable: &Value) -> Result<Vec<Value>, DataCloneError> {
    let g = Value::Object(vm.global);
    let arr_ctor = vm.get(&g, "Array").unwrap_or(Value::Undefined);
    let from_fn = vm.get(&arr_ctor, "from").unwrap_or(Value::Undefined);
    let arr = vm
        .call(&from_fn, arr_ctor, std::slice::from_ref(iterable))
        .map_err(|_| DataCloneError("failed to iterate Map/Set".into()))?;
    let len = vm.get(&arr, "length").ok().and_then(|v| vm.to_number(&v).ok()).unwrap_or(0.0) as usize;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(vm.get(&arr, &i.to_string()).unwrap_or(Value::Undefined));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Binary wire codec helpers

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_str(out: &mut Vec<u8>, s: &str) {
    put_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}

fn get_u8(b: &[u8], c: &mut usize) -> Result<u8, DataCloneError> {
    let v = *b.get(*c).ok_or_else(|| DataCloneError("unexpected EOF in clone stream".into()))?;
    *c += 1;
    Ok(v)
}
fn get_u32(b: &[u8], c: &mut usize) -> Result<u32, DataCloneError> {
    let s = b.get(*c..*c + 4).ok_or_else(|| DataCloneError("unexpected EOF in clone stream".into()))?;
    *c += 4;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn get_u64(b: &[u8], c: &mut usize) -> Result<u64, DataCloneError> {
    let s = b.get(*c..*c + 8).ok_or_else(|| DataCloneError("unexpected EOF in clone stream".into()))?;
    *c += 8;
    Ok(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}
fn get_str(b: &[u8], c: &mut usize) -> Result<String, DataCloneError> {
    let len = get_u32(b, c)? as usize;
    let s = b.get(*c..*c + len).ok_or_else(|| DataCloneError("truncated string in clone stream".into()))?;
    *c += len;
    String::from_utf8(s.to_vec()).map_err(|_| DataCloneError("invalid UTF-8 in clone stream".into()))
}

fn encode_val(out: &mut Vec<u8>, v: &CloneVal) {
    match v {
        CloneVal::Undefined => out.push(0),
        CloneVal::Null => out.push(1),
        CloneVal::Bool(false) => out.push(2),
        CloneVal::Bool(true) => out.push(3),
        CloneVal::Number(bits) => {
            out.push(4);
            put_u64(out, *bits);
        }
        CloneVal::BigInt(s) => {
            out.push(5);
            put_str(out, s);
        }
        CloneVal::String(s) => {
            out.push(6);
            put_str(out, s);
        }
        CloneVal::Node(id) => {
            out.push(7);
            put_u32(out, *id);
        }
    }
}

fn decode_val(b: &[u8], c: &mut usize) -> Result<CloneVal, DataCloneError> {
    match get_u8(b, c)? {
        0 => Ok(CloneVal::Undefined),
        1 => Ok(CloneVal::Null),
        2 => Ok(CloneVal::Bool(false)),
        3 => Ok(CloneVal::Bool(true)),
        4 => Ok(CloneVal::Number(get_u64(b, c)?)),
        5 => Ok(CloneVal::BigInt(get_str(b, c)?)),
        6 => Ok(CloneVal::String(get_str(b, c)?)),
        7 => Ok(CloneVal::Node(get_u32(b, c)?)),
        t => Err(DataCloneError(format!("unknown clone value tag {t}"))),
    }
}

fn encode_node(out: &mut Vec<u8>, n: &CloneNode) {
    match n {
        CloneNode::Object(pairs) => {
            out.push(1);
            put_u32(out, pairs.len() as u32);
            for (k, v) in pairs {
                put_str(out, k);
                encode_val(out, v);
            }
        }
        CloneNode::Array { length, elements, props } => {
            out.push(2);
            put_u32(out, *length);
            put_u32(out, elements.len() as u32);
            for (i, v) in elements {
                put_u32(out, *i);
                encode_val(out, v);
            }
            put_u32(out, props.len() as u32);
            for (k, v) in props {
                put_str(out, k);
                encode_val(out, v);
            }
        }
        CloneNode::Date(bits) => {
            out.push(3);
            put_u64(out, *bits);
        }
        CloneNode::RegExp { source, flags } => {
            out.push(4);
            put_str(out, source);
            put_str(out, flags);
        }
        CloneNode::Map(entries) => {
            out.push(5);
            put_u32(out, entries.len() as u32);
            for (k, v) in entries {
                encode_val(out, k);
                encode_val(out, v);
            }
        }
        CloneNode::Set(items) => {
            out.push(6);
            put_u32(out, items.len() as u32);
            for v in items {
                encode_val(out, v);
            }
        }
        CloneNode::Error { name, message, stack, dom_exception } => {
            out.push(7);
            put_str(out, name);
            put_str(out, message);
            // Bit 0: a stack string follows. Bit 1: the error is a DOMException.
            let flags = u8::from(stack.is_some()) | (u8::from(*dom_exception) << 1);
            out.push(flags);
            if let Some(st) = stack {
                put_str(out, st);
            }
        }
        // Shared memory can't be written out; decoding this tag reports the error.
        CloneNode::SharedBuffer { .. } => out.push(SHARED_BUFFER_TAG),
        CloneNode::ArrayBuffer(bytes) => {
            out.push(8);
            put_u32(out, bytes.len() as u32);
            out.extend_from_slice(bytes);
        }
        CloneNode::TypedArray { kind, buffer_node, byte_offset, length } => {
            out.push(9);
            out.push(*kind as u8);
            put_u32(out, *buffer_node);
            put_u32(out, *byte_offset);
            put_u32(out, *length);
        }
        CloneNode::DataView { buffer_node, byte_offset, byte_length } => {
            out.push(10);
            put_u32(out, *buffer_node);
            put_u32(out, *byte_offset);
            put_u32(out, *byte_length);
        }
        CloneNode::MessagePort(pid) => {
            out.push(11);
            put_u64(out, pid.0);
        }
        CloneNode::Platform { interface, numbers } => {
            out.push(12);
            put_str(out, interface);
            put_u32(out, numbers.len() as u32);
            for n in numbers {
                put_u64(out, n.to_bits());
            }
        }
    }
}

fn decode_node(b: &[u8], c: &mut usize) -> Result<CloneNode, DataCloneError> {
    match get_u8(b, c)? {
        1 => {
            let len = get_u32(b, c)? as usize;
            let mut pairs = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                let k = get_str(b, c)?;
                let v = decode_val(b, c)?;
                pairs.push((k, v));
            }
            Ok(CloneNode::Object(pairs))
        }
        2 => {
            let length = get_u32(b, c)?;
            let elen = get_u32(b, c)? as usize;
            let mut elements = Vec::with_capacity(elen.min(1024));
            for _ in 0..elen {
                let idx = get_u32(b, c)?;
                let v = decode_val(b, c)?;
                elements.push((idx, v));
            }
            let plen = get_u32(b, c)? as usize;
            let mut props = Vec::with_capacity(plen.min(1024));
            for _ in 0..plen {
                let k = get_str(b, c)?;
                let v = decode_val(b, c)?;
                props.push((k, v));
            }
            Ok(CloneNode::Array { length, elements, props })
        }
        3 => Ok(CloneNode::Date(get_u64(b, c)?)),
        4 => Ok(CloneNode::RegExp { source: get_str(b, c)?, flags: get_str(b, c)? }),
        5 => {
            let len = get_u32(b, c)? as usize;
            let mut entries = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                let k = decode_val(b, c)?;
                let v = decode_val(b, c)?;
                entries.push((k, v));
            }
            Ok(CloneNode::Map(entries))
        }
        6 => {
            let len = get_u32(b, c)? as usize;
            let mut items = Vec::with_capacity(len.min(1024));
            for _ in 0..len {
                items.push(decode_val(b, c)?);
            }
            Ok(CloneNode::Set(items))
        }
        7 => {
            let name = get_str(b, c)?;
            let message = get_str(b, c)?;
            let flags = get_u8(b, c)?;
            let stack = if flags & 1 != 0 { Some(get_str(b, c)?) } else { None };
            Ok(CloneNode::Error { name, message, stack, dom_exception: flags & 2 != 0 })
        }
        SHARED_BUFFER_TAG => Err(DataCloneError("a SharedArrayBuffer cannot be serialized".into())),
        8 => {
            let len = get_u32(b, c)? as usize;
            if len > MAX_CLONE_BYTES {
                return Err(DataCloneError("ArrayBuffer exceeds max clone size".into()));
            }
            let slice = b.get(*c..*c + len).ok_or_else(|| DataCloneError("truncated ArrayBuffer".into()))?;
            *c += len;
            Ok(CloneNode::ArrayBuffer(slice.to_vec()))
        }
        9 => {
            let kind = CloneTypedArrayKind::from_tag(get_u8(b, c)?)
                .ok_or_else(|| DataCloneError("invalid TypedArray kind tag".into()))?;
            Ok(CloneNode::TypedArray {
                kind,
                buffer_node: get_u32(b, c)?,
                byte_offset: get_u32(b, c)?,
                length: get_u32(b, c)?,
            })
        }
        10 => Ok(CloneNode::DataView {
            buffer_node: get_u32(b, c)?,
            byte_offset: get_u32(b, c)?,
            byte_length: get_u32(b, c)?,
        }),
        11 => Ok(CloneNode::MessagePort(PortId(get_u64(b, c)?))),
        12 => {
            let interface = get_str(b, c)?;
            if !PLATFORM_INTERFACES.contains(&interface.as_str()) {
                return Err(DataCloneError(format!("unknown platform interface {interface}")));
            }
            let len = get_u32(b, c)? as usize;
            if len > MAX_PLATFORM_NUMBERS {
                return Err(DataCloneError("platform object carries too many values".into()));
            }
            let mut numbers = Vec::with_capacity(len);
            for _ in 0..len {
                numbers.push(f64::from_bits(get_u64(b, c)?));
            }
            Ok(CloneNode::Platform { interface, numbers })
        }
        t => Err(DataCloneError(format!("unknown clone node tag {t}"))),
    }
}
