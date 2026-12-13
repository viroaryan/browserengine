//! Sovereign zero-dependency binary persistence engine (`NSDB` Snapshot + CRC-32 framed WAL).
//!
//! Provides atomic temp-file + rename snapshot persistence and CRC-32 integrity-verified
//! Write-Ahead Log (WAL) frames so IndexedDB, CacheStorage, and OPFS survive browser restarts
//! and recover cleanly from torn writes without external database dependencies.
#![forbid(unsafe_code)]

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::key::StorageError;

/// Magic header for Nirvana Storage binary snapshot & WAL files (`NSDB` v1).
pub const FILE_MAGIC: &[u8; 4] = b"NSDB";
pub const FORMAT_VERSION: u16 = 1;

/// Standard IEEE 802.3 CRC-32 checksum (pure safe Rust, zero external crates).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Sanitizes an origin string (e.g. `https://example.com:8443`) into a safe directory name
/// with a collision-resistant 64-bit FNV-1a suffix.
pub fn origin_dir_name(origin: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in origin.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let clean: String = origin
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .take(40)
        .collect();
    format!("{clean}_{hash:016x}")
}

/// Binary writer helper with little-endian primitives.
#[derive(Default)]
pub struct BinWriter {
    pub buf: Vec<u8>,
}

impl BinWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }

    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    pub fn raw(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
}

/// Binary reader helper with strict bounds checks.
pub struct BinReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn u8(&mut self) -> Result<u8, StorageError> {
        let b = *self.buf.get(self.pos).ok_or_else(|| StorageError::IoError("unexpected EOF (u8)".into()))?;
        self.pos += 1;
        Ok(b)
    }

    pub fn bool(&mut self) -> Result<bool, StorageError> {
        Ok(self.u8()? != 0)
    }

    pub fn u16(&mut self) -> Result<u16, StorageError> {
        let s = self.raw(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    pub fn u32(&mut self) -> Result<u32, StorageError> {
        let s = self.raw(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    pub fn u64(&mut self) -> Result<u64, StorageError> {
        let s = self.raw(8)?;
        Ok(u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
    }

    pub fn raw(&mut self, n: usize) -> Result<&'a [u8], StorageError> {
        let end = self.pos.checked_add(n).ok_or_else(|| StorageError::IoError("reader offset overflow".into()))?;
        if end > self.buf.len() {
            return Err(StorageError::IoError(format!("unexpected EOF reading {n} bytes")));
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn bytes(&mut self) -> Result<&'a [u8], StorageError> {
        let len = self.u32()? as usize;
        self.raw(len)
    }

    pub fn str(&mut self) -> Result<String, StorageError> {
        let b = self.bytes()?;
        std::str::from_utf8(b)
            .map(|s| s.to_string())
            .map_err(|_| StorageError::IoError("corrupt utf-8 string".into()))
    }

    pub fn pos_mut(&mut self) -> &mut usize {
        &mut self.pos
    }

    pub fn as_slice(&self) -> &'a [u8] {
        self.buf
    }
}

/// Writes a checksummed `NSDB` snapshot file atomically using `.tmp` + `sync_all` + rename.
pub fn write_atomic_snapshot(path: &Path, payload: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| StorageError::IoError(e.to_string()))?;
    }
    let tmp_path = temp_path_for(path);
    let checksum = crc32(payload);
    let mut header = Vec::with_capacity(14 + payload.len());
    header.extend_from_slice(FILE_MAGIC);
    header.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    header.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    header.extend_from_slice(&checksum.to_le_bytes());
    header.extend_from_slice(payload);

    {
        let mut f = File::create(&tmp_path).map_err(|e| StorageError::IoError(e.to_string()))?;
        f.write_all(&header).map_err(|e| StorageError::IoError(e.to_string()))?;
        f.sync_all().map_err(|e| StorageError::IoError(e.to_string()))?;
    }

    // On Windows, `fs::rename` fails if destination exists; remove existing destination first
    // only after the new `.tmp` file is fully fsynced.
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp_path, path).map_err(|e| StorageError::IoError(e.to_string()))
}

/// Reads and CRC-verifies a `NSDB` snapshot file. Returns `Ok(None)` if the file does not exist.
pub fn read_verified_snapshot(path: &Path) -> Result<Option<Vec<u8>>, StorageError> {
    if !path.exists() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| StorageError::IoError(e.to_string()))?
        .read_to_end(&mut bytes)
        .map_err(|e| StorageError::IoError(e.to_string()))?;

    if bytes.len() < 14 || &bytes[0..4] != FILE_MAGIC {
        return Err(StorageError::IoError("invalid NSDB snapshot header".into()));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != FORMAT_VERSION {
        return Err(StorageError::IoError(format!("unsupported NSDB version {version}")));
    }
    let len = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
    let expected_crc = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
    if bytes.len() < 14 + len {
        return Err(StorageError::IoError("truncated NSDB snapshot payload".into()));
    }
    let payload = &bytes[14..14 + len];
    let actual_crc = crc32(payload);
    if actual_crc != expected_crc {
        return Err(StorageError::IoError(format!(
            "NSDB snapshot CRC mismatch: expected 0x{expected_crc:08X}, got 0x{actual_crc:08X}"
        )));
    }
    Ok(Some(payload.to_vec()))
}

/// Appends one CRC-32 framed record to a Write-Ahead Log file (`[len:u32][crc:u32][payload]`).
pub fn append_wal_frame(path: &Path, payload: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| StorageError::IoError(e.to_string()))?;
    }
    let checksum = crc32(payload);
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&checksum.to_le_bytes());
    frame.extend_from_slice(payload);

    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| StorageError::IoError(e.to_string()))?;
    f.write_all(&frame).map_err(|e| StorageError::IoError(e.to_string()))?;
    f.sync_data().map_err(|e| StorageError::IoError(e.to_string()))
}

/// Reads all valid consecutive WAL frames, safely stopping at any torn/corrupt tail frame.
/// Returns `(valid_frames, had_torn_tail)`.
pub fn read_wal_frames(path: &Path) -> Result<(Vec<Vec<u8>>, bool), StorageError> {
    if !path.exists() {
        return Ok((Vec::new(), false));
    }
    let mut data = Vec::new();
    File::open(path)
        .map_err(|e| StorageError::IoError(e.to_string()))?
        .read_to_end(&mut data)
        .map_err(|e| StorageError::IoError(e.to_string()))?;

    let mut frames = Vec::new();
    let mut pos = 0usize;
    let mut torn = false;
    while pos < data.len() {
        if pos + 8 > data.len() {
            torn = true;
            break;
        }
        let len = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let expected_crc =
            u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
        if pos + 8 + len > data.len() {
            torn = true;
            break;
        }
        let payload = &data[pos + 8..pos + 8 + len];
        if crc32(payload) != expected_crc {
            torn = true;
            break;
        }
        frames.push(payload.to_vec());
        pos += 8 + len;
    }
    Ok((frames, torn))
}

/// Truncates/removes a WAL file after snapshot compaction succeeds.
pub fn clear_wal(path: &Path) -> Result<(), StorageError> {
    if path.exists() {
        fs::remove_file(path).map_err(|e| StorageError::IoError(e.to_string()))?;
    }
    Ok(())
}

fn temp_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}
