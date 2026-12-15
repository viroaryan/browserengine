//! `Uint8Array` base64 and hex conversion (ECMA-262 2026, from the
//! "ArrayBuffer to/from Base64" proposal): `Uint8Array.fromBase64`,
//! `Uint8Array.fromHex`, and `Uint8Array.prototype.{toBase64, toHex, setFromBase64,
//! setFromHex}`.
//!
//! The decoders work on UTF-16 code units and follow the spec algorithms
//! `FromBase64` / `FromHex` step by step, including the partial-result rules: a
//! decode that fails part way still reports how much input it consumed and the bytes
//! it produced, so `setFromBase64` writes those bytes before it throws.

use std::rc::Rc;

use crate::heap::*;
use crate::typed_array::{arg, method};
use crate::value::Val;
use crate::vm::Vm;

type R = Result<Val, Val>;

const STD_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Alphabet {
    Base64,
    Base64Url,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LastChunk {
    Loose,
    Strict,
    StopBeforePartial,
}

/// The outcome of `FromBase64` / `FromHex`: code units read, bytes decoded, and
/// whether decoding stopped at an error (a SyntaxError in the spec).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Decoded {
    pub read: usize,
    pub bytes: Vec<u8>,
    pub error: bool,
}

// ---------------------------------------------------------------------------
// Pure algorithms (no VM), unit-tested below.

fn is_ascii_ws(u: u16) -> bool {
    matches!(u, 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

fn skip_ws(s: &[u16], mut i: usize) -> usize {
    while i < s.len() && is_ascii_ws(s[i]) {
        i += 1;
    }
    i
}

fn b64_value(u: u16) -> Option<u8> {
    match u {
        0x41..=0x5A => Some((u - 0x41) as u8),
        0x61..=0x7A => Some((u - 0x61 + 26) as u8),
        0x30..=0x39 => Some((u - 0x30 + 52) as u8),
        0x2B => Some(62),
        0x2F => Some(63),
        _ => None,
    }
}

/// DecodeBase64Chunk: 2, 3 or 4 sextets into 1, 2 or 3 bytes. With
/// `throw_on_extra_bits`, nonzero bits past the last whole byte are an error (`None`).
fn decode_chunk(chunk: &[u8], throw_on_extra_bits: bool) -> Option<Vec<u8>> {
    let mut s = [0u8; 4];
    s[..chunk.len()].copy_from_slice(chunk);
    let n = (u32::from(s[0]) << 18) | (u32::from(s[1]) << 12) | (u32::from(s[2]) << 6) | u32::from(s[3]);
    let b = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
    match chunk.len() {
        2 => {
            if throw_on_extra_bits && b[1] != 0 {
                return None;
            }
            Some(vec![b[0]])
        }
        3 => {
            if throw_on_extra_bits && b[2] != 0 {
                return None;
            }
            Some(vec![b[0], b[1]])
        }
        _ => Some(b.to_vec()),
    }
}

/// FromBase64 (string, alphabet, lastChunkHandling, maxLength).
pub(crate) fn from_base64(s: &[u16], alphabet: Alphabet, last: LastChunk, max_length: usize) -> Decoded {
    let mut bytes = Vec::new();
    let mut read = 0usize;
    if max_length == 0 {
        return Decoded { read: 0, bytes, error: false };
    }
    let mut chunk: Vec<u8> = Vec::with_capacity(4);
    let len = s.len();
    let mut index = 0usize;
    let fail = |read: usize, bytes: Vec<u8>| Decoded { read, bytes, error: true };
    loop {
        index = skip_ws(s, index);
        if index == len {
            if !chunk.is_empty() {
                match last {
                    LastChunk::StopBeforePartial => return Decoded { read, bytes, error: false },
                    LastChunk::Loose => {
                        if chunk.len() == 1 {
                            return fail(read, bytes);
                        }
                        bytes.extend(decode_chunk(&chunk, false).expect("loose never fails"));
                    }
                    LastChunk::Strict => return fail(read, bytes),
                }
            }
            return Decoded { read: len, bytes, error: false };
        }
        let mut ch = s[index];
        index += 1;
        if ch == u16::from(b'=') {
            if chunk.len() < 2 {
                return fail(read, bytes);
            }
            index = skip_ws(s, index);
            if chunk.len() == 2 {
                if index == len {
                    if last == LastChunk::StopBeforePartial {
                        return Decoded { read, bytes, error: false };
                    }
                    return fail(read, bytes);
                }
                if s[index] == u16::from(b'=') {
                    index = skip_ws(s, index + 1);
                }
            }
            if index < len {
                return fail(read, bytes);
            }
            let strict = last == LastChunk::Strict;
            match decode_chunk(&chunk, strict) {
                Some(b) => bytes.extend(b),
                None => return fail(read, bytes),
            }
            return Decoded { read: len, bytes, error: false };
        }
        if alphabet == Alphabet::Base64Url {
            if ch == u16::from(b'+') || ch == u16::from(b'/') {
                return fail(read, bytes);
            } else if ch == u16::from(b'-') {
                ch = u16::from(b'+');
            } else if ch == u16::from(b'_') {
                ch = u16::from(b'/');
            }
        }
        let Some(v) = b64_value(ch) else { return fail(read, bytes) };
        let remaining = max_length - bytes.len();
        if (remaining == 1 && chunk.len() == 2) || (remaining == 2 && chunk.len() == 3) {
            return Decoded { read, bytes, error: false };
        }
        chunk.push(v);
        if chunk.len() == 4 {
            bytes.extend(decode_chunk(&chunk, false).expect("full chunk"));
            chunk.clear();
            read = index;
            if bytes.len() == max_length {
                return Decoded { read, bytes, error: false };
            }
        }
    }
}

fn hex_value(u: u16) -> Option<u8> {
    match u {
        0x30..=0x39 => Some((u - 0x30) as u8),
        0x41..=0x46 => Some((u - 0x41 + 10) as u8),
        0x61..=0x66 => Some((u - 0x61 + 10) as u8),
        _ => None,
    }
}

/// FromHex (string, maxLength).
pub(crate) fn from_hex(s: &[u16], max_length: usize) -> Decoded {
    let mut bytes = Vec::new();
    if s.len() % 2 != 0 {
        return Decoded { read: 0, bytes, error: true };
    }
    let mut read = 0usize;
    while read < s.len() && bytes.len() < max_length {
        let (Some(hi), Some(lo)) = (hex_value(s[read]), hex_value(s[read + 1])) else {
            return Decoded { read, bytes, error: true };
        };
        read += 2;
        bytes.push((hi << 4) | lo);
    }
    Decoded { read, bytes, error: false }
}

/// Encodes `bytes` as base64 (or base64url), with or without `=` padding.
pub(crate) fn encode_base64(bytes: &[u8], alphabet: Alphabet, omit_padding: bool) -> String {
    let table = match alphabet {
        Alphabet::Base64 => STD_ALPHABET,
        Alphabet::Base64Url => URL_ALPHABET,
    };
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut chunks = bytes.chunks_exact(3);
    for c in &mut chunks {
        let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
        for shift in [18, 12, 6, 0] {
            out.push(table[((n >> shift) & 63) as usize] as char);
        }
    }
    match chunks.remainder() {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(table[(n >> 18) as usize & 63] as char);
            out.push(table[(n >> 12) as usize & 63] as char);
            if !omit_padding {
                out.push_str("==");
            }
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(table[(n >> 18) as usize & 63] as char);
            out.push(table[(n >> 12) as usize & 63] as char);
            out.push(table[(n >> 6) as usize & 63] as char);
            if !omit_padding {
                out.push('=');
            }
        }
        _ => {}
    }
    out
}

/// Encodes `bytes` as lowercase hex.
pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}

// ---------------------------------------------------------------------------
// Builtins

pub(crate) fn install(vm: &mut Vm) {
    let ctor = vm.realm.typed_array_ctors[TypedArrayKind::Uint8 as usize];
    let proto = vm.realm.typed_array_protos[TypedArrayKind::Uint8 as usize];
    method(vm, ctor, "fromBase64", 1, u8_from_base64);
    method(vm, ctor, "fromHex", 1, u8_from_hex);
    method(vm, proto, "toBase64", 0, u8_to_base64);
    method(vm, proto, "toHex", 0, u8_to_hex);
    method(vm, proto, "setFromBase64", 1, u8_set_from_base64);
    method(vm, proto, "setFromHex", 1, u8_set_from_hex);
}

/// The code units of a String argument, or a TypeError for any other value.
fn string_units(vm: &mut Vm, v: &Val) -> Result<Vec<u16>, Val> {
    match v {
        Val::String(_) | Val::Rope(_) => {
            let s = vm.to_string_v(v)?;
            Ok(s.encode_utf16().collect())
        }
        _ => Err(vm.type_error_v("Argument must be a string")),
    }
}

/// GetOptionsObject.
fn options_object(vm: &mut Vm, v: &Val) -> Result<Option<ObjRef>, Val> {
    match v {
        Val::Undefined => Ok(None),
        Val::Object(o) => Ok(Some(*o)),
        _ => Err(vm.type_error_v("Options must be an object")),
    }
}

fn get_opt(vm: &mut Vm, opts: Option<ObjRef>, key: &str) -> R {
    match opts {
        Some(o) => vm.get_v(&Val::Object(o), key),
        None => Ok(Val::Undefined),
    }
}

/// A string option's value without coercion: only primitive strings match.
fn string_option(vm: &mut Vm, v: &Val) -> Result<Option<Rc<str>>, Val> {
    match v {
        Val::String(_) | Val::Rope(_) => Ok(Some(vm.to_string_v(v)?)),
        _ => Ok(None),
    }
}

fn get_alphabet(vm: &mut Vm, opts: Option<ObjRef>) -> Result<Alphabet, Val> {
    let v = get_opt(vm, opts, "alphabet")?;
    if v.is_undefined() {
        return Ok(Alphabet::Base64);
    }
    match string_option(vm, &v)?.as_deref() {
        Some("base64") => Ok(Alphabet::Base64),
        Some("base64url") => Ok(Alphabet::Base64Url),
        _ => Err(vm.type_error_v("alphabet must be \"base64\" or \"base64url\"")),
    }
}

fn get_last_chunk(vm: &mut Vm, opts: Option<ObjRef>) -> Result<LastChunk, Val> {
    let v = get_opt(vm, opts, "lastChunkHandling")?;
    if v.is_undefined() {
        return Ok(LastChunk::Loose);
    }
    match string_option(vm, &v)?.as_deref() {
        Some("loose") => Ok(LastChunk::Loose),
        Some("strict") => Ok(LastChunk::Strict),
        Some("stop-before-partial") => Ok(LastChunk::StopBeforePartial),
        _ => Err(vm.type_error_v("lastChunkHandling must be \"loose\", \"strict\" or \"stop-before-partial\"")),
    }
}

/// ValidateUint8Array: `v` is a `Uint8Array` (detachment is checked later).
fn validate_u8(vm: &mut Vm, v: &Val) -> Result<ObjRef, Val> {
    if let Val::Object(o) = v
        && let ObjectKind::TypedArray { kind: TypedArrayKind::Uint8, .. } = vm.heap.get(*o).kind
    {
        return Ok(*o);
    }
    Err(vm.type_error_v("Receiver must be a Uint8Array"))
}

/// The view's buffer, byte offset and current length, or a TypeError when the
/// buffer is detached or the view is out of bounds.
fn u8_record(vm: &mut Vm, o: ObjRef) -> Result<(ObjRef, usize, usize), Val> {
    let ObjectKind::TypedArray { kind, buffer, byte_offset, length } = vm.heap.get(o).kind else {
        return Err(vm.type_error_v("Receiver must be a Uint8Array"));
    };
    match vm.typed_array_len(kind, buffer, byte_offset, length) {
        Some(len) => Ok((buffer, byte_offset, len)),
        None => Err(vm.type_error_v("Uint8Array buffer is detached or out of bounds")),
    }
}

/// GetUint8ArrayBytes.
fn u8_bytes(vm: &mut Vm, o: ObjRef) -> Result<Vec<u8>, Val> {
    let (buf, off, len) = u8_record(vm, o)?;
    let ObjectKind::ArrayBuffer { data, .. } = &vm.heap.get(buf).kind else { return Ok(Vec::new()) };
    Ok(data.bytes()[off..off + len].to_vec())
}

/// SetUint8ArrayBytes: writes `bytes` at the start of the view.
fn u8_write(vm: &mut Vm, buf: ObjRef, off: usize, bytes: &[u8]) {
    if let ObjectKind::ArrayBuffer { data, .. } = &mut vm.heap.get_mut(buf).kind {
        data.bytes_mut()[off..off + bytes.len()].copy_from_slice(bytes);
    }
}

fn new_u8_array(vm: &mut Vm, bytes: Vec<u8>) -> R {
    let proto = vm.realm.typed_array_protos[TypedArrayKind::Uint8 as usize];
    let (o, buf) = crate::typed_array::alloc_ta(vm, TypedArrayKind::Uint8, bytes.len(), proto)?;
    u8_write(vm, buf, 0, &bytes);
    Ok(Val::Object(o))
}

fn decode_error(vm: &mut Vm, what: &str) -> Val {
    vm.syntax_error_v(&format!("Invalid {what} string"))
}

fn read_written(vm: &mut Vm, read: usize, written: usize) -> R {
    let r = vm.new_object_v();
    let Val::Object(o) = r else { unreachable!() };
    vm.heap.insert_prop(o, Rc::from("read"), Property::data(Val::Number(read as f64)));
    vm.heap.insert_prop(o, Rc::from("written"), Property::data(Val::Number(written as f64)));
    Ok(r)
}

const MAX_LEN: usize = (1usize << 53) - 1;

fn u8_from_base64(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = string_units(vm, &arg(args, 0))?;
    let opts = options_object(vm, &arg(args, 1))?;
    let alphabet = get_alphabet(vm, opts)?;
    let last = get_last_chunk(vm, opts)?;
    let d = from_base64(&s, alphabet, last, MAX_LEN);
    if d.error {
        return Err(decode_error(vm, "base64"));
    }
    new_u8_array(vm, d.bytes)
}

fn u8_from_hex(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let s = string_units(vm, &arg(args, 0))?;
    let d = from_hex(&s, MAX_LEN);
    if d.error {
        return Err(decode_error(vm, "hex"));
    }
    new_u8_array(vm, d.bytes)
}

fn u8_to_base64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = validate_u8(vm, &this)?;
    let opts = options_object(vm, &arg(args, 0))?;
    let alphabet = get_alphabet(vm, opts)?;
    let omit = get_opt(vm, opts, "omitPadding")?.truthy();
    let bytes = u8_bytes(vm, o)?;
    Ok(Val::str(&encode_base64(&bytes, alphabet, omit)))
}

fn u8_to_hex(vm: &mut Vm, this: Val, _args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = validate_u8(vm, &this)?;
    let bytes = u8_bytes(vm, o)?;
    Ok(Val::str(&encode_hex(&bytes)))
}

fn u8_set_from_base64(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = validate_u8(vm, &this)?;
    if vm.ta_is_immutable(o) {
        return Err(vm.type_error_v("Cannot write into a Uint8Array backed by an immutable ArrayBuffer"));
    }
    let s = string_units(vm, &arg(args, 0))?;
    let opts = options_object(vm, &arg(args, 1))?;
    let alphabet = get_alphabet(vm, opts)?;
    let last = get_last_chunk(vm, opts)?;
    let (buf, off, len) = u8_record(vm, o)?;
    let d = from_base64(&s, alphabet, last, len);
    u8_write(vm, buf, off, &d.bytes);
    if d.error {
        return Err(decode_error(vm, "base64"));
    }
    read_written(vm, d.read, d.bytes.len())
}

fn u8_set_from_hex(vm: &mut Vm, this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let o = validate_u8(vm, &this)?;
    if vm.ta_is_immutable(o) {
        return Err(vm.type_error_v("Cannot write into a Uint8Array backed by an immutable ArrayBuffer"));
    }
    let s = string_units(vm, &arg(args, 0))?;
    let (buf, off, len) = u8_record(vm, o)?;
    let d = from_hex(&s, len);
    u8_write(vm, buf, off, &d.bytes);
    if d.error {
        return Err(decode_error(vm, "hex"));
    }
    read_written(vm, d.read, d.bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn dec(s: &str, last: LastChunk) -> Decoded {
        from_base64(&u(s), Alphabet::Base64, last, MAX_LEN)
    }

    #[test]
    fn encodes_rfc4648_vectors() {
        let cases = [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")];
        for (plain, enc) in cases {
            assert_eq!(encode_base64(plain.as_bytes(), Alphabet::Base64, false), enc);
            assert_eq!(dec(enc, LastChunk::Strict).bytes, plain.as_bytes());
            assert_eq!(encode_base64(plain.as_bytes(), Alphabet::Base64, true), enc.trim_end_matches('='));
        }
        assert_eq!(encode_base64(&[0xfb, 0xff], Alphabet::Base64Url, false), "-_8=");
        assert_eq!(encode_hex(&[0, 0x7f, 0xff]), "007fff");
    }

    #[test]
    fn round_trips_every_length() {
        let data: Vec<u8> = (0..=255u8).collect();
        for n in 0..data.len() {
            for alpha in [Alphabet::Base64, Alphabet::Base64Url] {
                for omit in [false, true] {
                    let e = encode_base64(&data[..n], alpha, omit);
                    let d = from_base64(&u(&e), alpha, if omit { LastChunk::Loose } else { LastChunk::Strict }, MAX_LEN);
                    assert!(!d.error, "len {n}");
                    assert_eq!(d.bytes, &data[..n]);
                }
            }
            let h = encode_hex(&data[..n]);
            assert_eq!(from_hex(&u(&h), MAX_LEN).bytes, &data[..n]);
        }
    }

    #[test]
    fn last_chunk_handling() {
        assert!(dec("Zg", LastChunk::Strict).error);
        assert_eq!(dec("Zg", LastChunk::Loose).bytes, b"f");
        let d = dec("Zm9vZg", LastChunk::StopBeforePartial);
        assert_eq!((d.read, d.bytes.as_slice(), d.error), (4, &b"foo"[..], false));
        // Nonzero padding bits only fail in strict mode.
        assert!(dec("Zh==", LastChunk::Strict).error);
        assert_eq!(dec("Zh==", LastChunk::Loose).bytes, b"f");
        assert!(dec("Z", LastChunk::Loose).error);
        assert!(dec("Zg=", LastChunk::Loose).error);
        assert!(!dec("Zg=", LastChunk::StopBeforePartial).error);
        assert!(dec("Zg==Zg==", LastChunk::Loose).error);
        assert_eq!(dec(" Z g = = ", LastChunk::Strict).bytes, b"f");
    }

    #[test]
    fn rejects_bad_characters() {
        assert!(dec("Zm9v!", LastChunk::Loose).error);
        assert!(from_base64(&u("Zm+v"), Alphabet::Base64Url, LastChunk::Loose, MAX_LEN).error);
        assert!(from_hex(&u("abc"), MAX_LEN).error);
        let d = from_hex(&u("aabbzz"), MAX_LEN);
        assert_eq!((d.read, d.bytes.as_slice(), d.error), (4, &[0xaa, 0xbb][..], true));
    }

    #[test]
    fn respects_max_length() {
        let d = from_base64(&u("Zm9vYmFy"), Alphabet::Base64, LastChunk::Loose, 4);
        assert_eq!((d.read, d.bytes.as_slice()), (4, &b"foo"[..]));
        let d = from_base64(&u("Zm9vYmFy"), Alphabet::Base64, LastChunk::Loose, 3);
        assert_eq!((d.read, d.bytes.as_slice()), (4, &b"foo"[..]));
        let d = from_hex(&u("aabbcc"), 2);
        assert_eq!((d.read, d.bytes.len()), (4, 2));
    }
}
