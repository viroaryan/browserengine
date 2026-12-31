//! Sovereign W3C Push API, Background Sync, Periodic Background Sync, and
//! Navigation Preload Engine for Service Workers (`#![forbid(unsafe_code)]`).
//!
//! Implements:
//! - **W3C Push API**:
//!   - [`VapidKey`] with strict RFC 4648 §5 Base64URL codec and full NIST P-256
//!     (`secp256r1`) uncompressed SEC1 EC point verification ($y^2 \equiv x^3 - 3x + b \pmod p$)
//!     in pure safe Rust (zero external crypto crates).
//!   - [`PushManager`], [`PushSubscription`], [`PushSubscriptionOptions`], [`PushMessageData`],
//!     [`PushPermissionState`], `userVisibleOnly` policy enforcement, mismatched VAPID key
//!     rejection, subscription expiry & pruning, on-curve `p256dh` key generation, and
//!     CRC-32 verified `NSDB` disk persistence.
//! - **W3C Background Sync**:
//!   - [`SyncManager`], [`SyncRegistration`], [`SyncEventRecord`], per-scope tag deduplication,
//!     online/offline scheduling, exponential backoff retry queue with `last_chance` signaling,
//!     and persistence.
//! - **W3C Periodic Background Sync**:
//!   - [`PeriodicSyncManager`], [`PeriodicSyncRegistration`], [`PeriodicSyncBudget`],
//!     platform `minInterval` clamping, site-engagement scaling, sliding-window budget
//!     throttling, and persistence.
//! - **W3C Navigation Preload**:
//!   - [`NavigationPreloadManager`] with RFC 9110 header value validation,
//!     `Service-Worker-Navigation-Preload` header injection, and [`NavigationPreloadHandle`]
//!     response/cancel lifecycle.
//! - **Unified [`PushSyncHub`]** coordinating all four managers with origin-scoped eviction
//!   and atomic `NSDB` snapshot persistence.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nirvana_storage::wal::{BinReader, BinWriter, read_verified_snapshot, write_atomic_snapshot};

use crate::scope::{NavigationPreloadState, SwError};

/// Format tag for `PushSyncHub` binary snapshots.
const PUSH_SYNC_SNAPSHOT_MAGIC: &[u8; 4] = b"NSPS";
const PUSH_SYNC_SNAPSHOT_VERSION: u16 = 1;

/// Default Push subscription lifetime (90 days in milliseconds).
pub const DEFAULT_PUSH_SUBSCRIPTION_TTL_MS: u64 = 90 * 24 * 60 * 60 * 1000;
/// Maximum Push payload size per RFC 8291 (4096 bytes).
pub const MAX_PUSH_PAYLOAD_BYTES: usize = 4096;
/// Maximum number of Background Sync retry attempts before marking permanently failed.
pub const DEFAULT_SYNC_MAX_ATTEMPTS: u32 = 5;
/// Initial exponential backoff delay for Background Sync retries (30 seconds).
pub const DEFAULT_SYNC_BASE_BACKOFF_MS: u64 = 30_000;
/// Maximum exponential backoff cap for Background Sync retries (1 hour).
pub const DEFAULT_SYNC_MAX_BACKOFF_MS: u64 = 3_600_000;
/// Platform floor for Periodic Background Sync `minInterval` (12 hours).
pub const DEFAULT_MIN_PERIODIC_INTERVAL_MS: u64 = 12 * 60 * 60 * 1000;
/// Default sliding window for Periodic Background Sync budget throttling (24 hours).
pub const DEFAULT_PERIODIC_BUDGET_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
/// Default max periodic sync fires per origin per 24-hour window.
pub const DEFAULT_PERIODIC_MAX_FIRES_PER_WINDOW: u32 = 4;
/// Standard W3C Navigation Preload HTTP request header name.
pub const NAVIGATION_PRELOAD_HEADER_NAME: &str = "Service-Worker-Navigation-Preload";

// =============================================================================
// Pure Safe Rust Base64URL (RFC 4648 §5) & NIST P-256 Finite Field / EC Math
// =============================================================================

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Encodes `input` into unpadded URL-safe Base64 (RFC 4648 §5).
pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = (u32::from(input[i]) << 16)
            | (u32::from(input[i + 1]) << 8)
            | u32::from(input[i + 2]);
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = u32::from(input[i]) << 16;
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
    } else if rem == 2 {
        let n = (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8);
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
    }
    out
}

/// Decodes URL-safe Base64 (RFC 4648 §5, optional `=` padding) into raw bytes.
pub fn base64url_decode(input: &str) -> Result<Vec<u8>, SwError> {
    let trimmed = input.trim().trim_end_matches('=');
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.len() % 4 == 1 {
        return Err(SwError::TypeError("invalid base64url length".into()));
    }
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => {
                return Err(SwError::TypeError(format!(
                    "invalid base64url character 0x{b:02x}"
                )));
            }
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 4 <= vals.len() {
        let n = (u32::from(vals[i]) << 18)
            | (u32::from(vals[i + 1]) << 12)
            | (u32::from(vals[i + 2]) << 6)
            | u32::from(vals[i + 3]);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
        out.push((n & 0xFF) as u8);
        i += 4;
    }
    let rem = vals.len() - i;
    if rem == 2 {
        let n = (u32::from(vals[i]) << 18) | (u32::from(vals[i + 1]) << 12);
        out.push(((n >> 16) & 0xFF) as u8);
    } else if rem == 3 {
        let n = (u32::from(vals[i]) << 18)
            | (u32::from(vals[i + 1]) << 12)
            | (u32::from(vals[i + 2]) << 6);
        out.push(((n >> 16) & 0xFF) as u8);
        out.push(((n >> 8) & 0xFF) as u8);
    }
    Ok(out)
}

/// 256-bit unsigned integer modulo the NIST P-256 prime
/// $p = 2^{256} - 2^{224} + 2^{192} + 2^{96} - 1$.
///
/// Represented as 4 little-endian `u64` limbs (`limbs[0]` is least significant).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Fp256([u64; 4]);

impl Fp256 {
    const ZERO: Self = Self([0, 0, 0, 0]);
    const ONE: Self = Self([1, 0, 0, 0]);

    /// NIST P-256 prime $p$.
    const P: [u64; 4] = [
        0xFFFF_FFFF_FFFF_FFFF,
        0x0000_0000_FFFF_FFFF,
        0x0000_0000_0000_0000,
        0xFFFF_FFFF_0000_0001,
    ];

    /// Curve coefficient $b = \text{0x5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b}$.
    const B: Self = Self([
        0x3bce_3c3e_27d2_604b,
        0x651d_06b0_cc53_b0f6,
        0xb3eb_bd55_7698_86bc,
        0x5ac6_35d8_aa3a_93e7,
    ]);

    /// Standard P-256 generator $G_x$.
    const GX: Self = Self([
        0xf4a1_3945_d898_c296,
        0x7703_7d81_2deb_33a0,
        0xf8bc_e6e5_63a4_40f2,
        0x6b17_d1f2_e12c_4247,
    ]);

    /// Standard P-256 generator $G_y$.
    const GY: Self = Self([
        0xcbb6_4068_37bf_51f5,
        0x2bce_3357_6b31_5ece,
        0x8ee7_eb4a_7c0f_9e16,
        0x4fe3_42e2_fe1a_7f9b,
    ]);

    fn from_be_bytes(bytes: &[u8; 32]) -> Option<Self> {
        let l3 = u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let l2 = u64::from_be_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
        ]);
        let l1 = u64::from_be_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]);
        let l0 = u64::from_be_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]);
        let limbs = [l0, l1, l2, l3];
        if Self::cmp_raw(&limbs, &Self::P) != std::cmp::Ordering::Less {
            return None;
        }
        Some(Self(limbs))
    }

    fn to_be_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&self.0[3].to_be_bytes());
        out[8..16].copy_from_slice(&self.0[2].to_be_bytes());
        out[16..24].copy_from_slice(&self.0[1].to_be_bytes());
        out[24..32].copy_from_slice(&self.0[0].to_be_bytes());
        out
    }

    fn cmp_raw(a: &[u64; 4], b: &[u64; 4]) -> std::cmp::Ordering {
        for i in (0..4).rev() {
            match a[i].cmp(&b[i]) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            }
        }
        std::cmp::Ordering::Equal
    }

    fn add_raw(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for i in 0..4 {
            let sum = u128::from(a[i]) + u128::from(b[i]) + carry;
            out[i] = sum as u64;
            carry = sum >> 64;
        }
        (out, carry != 0)
    }

    fn sub_raw(a: &[u64; 4], b: &[u64; 4]) -> ([u64; 4], bool) {
        let mut out = [0u64; 4];
        let mut borrow = 0u64;
        for i in 0..4 {
            let (d1, b1) = a[i].overflowing_sub(b[i]);
            let (d2, b2) = d1.overflowing_sub(borrow);
            out[i] = d2;
            borrow = u64::from(b1 || b2);
        }
        (out, borrow != 0)
    }

    fn add(self, rhs: Self) -> Self {
        let (sum, carry) = Self::add_raw(&self.0, &rhs.0);
        if carry || Self::cmp_raw(&sum, &Self::P) != std::cmp::Ordering::Less {
            let (reduced, _) = Self::sub_raw(&sum, &Self::P);
            Self(reduced)
        } else {
            Self(sum)
        }
    }

    fn sub(self, rhs: Self) -> Self {
        let (diff, borrow) = Self::sub_raw(&self.0, &rhs.0);
        if borrow {
            let (fixed, _) = Self::add_raw(&diff, &Self::P);
            Self(fixed)
        } else {
            Self(diff)
        }
    }

    /// Exact 256-bit modular multiplication `(self * rhs) mod p` via shift-and-add.
    fn mul(self, rhs: Self) -> Self {
        let mut acc = Self::ZERO;
        let mut base = self;
        for limb in rhs.0 {
            for bit in 0..64 {
                if ((limb >> bit) & 1) != 0 {
                    acc = acc.add(base);
                }
                base = base.add(base);
            }
        }
        acc
    }

    fn square(self) -> Self {
        self.mul(self)
    }

    /// Modular inverse $a^{p-2} \pmod p$ via Fermat's Little Theorem (square-and-multiply).
    fn inv(self) -> Option<Self> {
        if self == Self::ZERO {
            return None;
        }
        // p - 2
        let exp: [u64; 4] = [
            0xFFFF_FFFF_FFFF_FFFD,
            0x0000_0000_FFFF_FFFF,
            0x0000_0000_0000_0000,
            0xFFFF_FFFF_0000_0001,
        ];
        let mut result = Self::ONE;
        let mut base = self;
        for limb in exp {
            for bit in 0..64 {
                if ((limb >> bit) & 1) != 0 {
                    result = result.mul(base);
                }
                base = base.square();
            }
        }
        Some(result)
    }
}

/// Affine NIST P-256 point (or point at infinity).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct P256Point {
    x: Fp256,
    y: Fp256,
    infinity: bool,
}

impl P256Point {
    const INFINITY: Self = Self { x: Fp256::ZERO, y: Fp256::ZERO, infinity: true };
    const GENERATOR: Self = Self { x: Fp256::GX, y: Fp256::GY, infinity: false };

    /// Validates that `(x, y)` satisfies the NIST P-256 curve equation
    /// $y^2 \equiv x^3 - 3x + b \pmod p$.
    fn is_on_curve(x: Fp256, y: Fp256) -> bool {
        let lhs = y.square();
        let x2 = x.square();
        let x3 = x2.mul(x);
        let three_x = x.add(x).add(x);
        let rhs = x3.sub(three_x).add(Fp256::B);
        lhs == rhs
    }

    fn double(self) -> Self {
        if self.infinity || self.y == Fp256::ZERO {
            return Self::INFINITY;
        }
        // lambda = (3 * x^2 - 3) / (2 * y)
        let x2 = self.x.square();
        let three_x2 = x2.add(x2).add(x2);
        let three = Fp256([3, 0, 0, 0]);
        let num = three_x2.sub(three);
        let den = self.y.add(self.y);
        let Some(den_inv) = den.inv() else {
            return Self::INFINITY;
        };
        let lambda = num.mul(den_inv);
        let x3 = lambda.square().sub(self.x).sub(self.x);
        let y3 = lambda.mul(self.x.sub(x3)).sub(self.y);
        Self { x: x3, y: y3, infinity: false }
    }

    fn add(self, rhs: Self) -> Self {
        if self.infinity {
            return rhs;
        }
        if rhs.infinity {
            return self;
        }
        if self.x == rhs.x {
            if self.y == rhs.y {
                return self.double();
            }
            return Self::INFINITY;
        }
        let num = rhs.y.sub(self.y);
        let den = rhs.x.sub(self.x);
        let Some(den_inv) = den.inv() else {
            return Self::INFINITY;
        };
        let lambda = num.mul(den_inv);
        let x3 = lambda.square().sub(self.x).sub(rhs.x);
        let y3 = lambda.mul(self.x.sub(x3)).sub(self.y);
        Self { x: x3, y: y3, infinity: false }
    }

    /// Computes `[scalar] * G` for a non-zero 64-bit scalar (used to derive valid on-curve
    /// `p256dh` subscription keys).
    fn scalar_mul_generator(scalar: u64) -> Self {
        let s = if scalar == 0 { 1 } else { scalar };
        let mut acc = Self::INFINITY;
        let mut cur = Self::GENERATOR;
        for bit in 0..64 {
            if ((s >> bit) & 1) != 0 {
                acc = acc.add(cur);
            }
            cur = cur.double();
        }
        acc
    }

    fn to_uncompressed_sec1(self) -> [u8; 65] {
        let mut out = [0u8; 65];
        out[0] = 0x04;
        out[1..33].copy_from_slice(&self.x.to_be_bytes());
        out[33..65].copy_from_slice(&self.y.to_be_bytes());
        out
    }
}

/// Validates a 65-byte uncompressed SEC1 NIST P-256 public key (`0x04 || X || Y`).
pub fn validate_p256_uncompressed_point(bytes: &[u8]) -> Result<[u8; 65], SwError> {
    if bytes.len() != 65 {
        return Err(SwError::InvalidStateError(format!(
            "VAPID applicationServerKey must be 65 bytes (uncompressed P-256 point), got {} bytes",
            bytes.len()
        )));
    }
    if bytes[0] != 0x04 {
        return Err(SwError::InvalidStateError(format!(
            "VAPID applicationServerKey must use uncompressed SEC1 prefix 0x04 (got 0x{:02x})",
            bytes[0]
        )));
    }
    let mut xb = [0u8; 32];
    let mut yb = [0u8; 32];
    xb.copy_from_slice(&bytes[1..33]);
    yb.copy_from_slice(&bytes[33..65]);
    let x = Fp256::from_be_bytes(&xb).ok_or_else(|| {
        SwError::InvalidStateError("VAPID P-256 X coordinate is >= prime p".into())
    })?;
    let y = Fp256::from_be_bytes(&yb).ok_or_else(|| {
        SwError::InvalidStateError("VAPID P-256 Y coordinate is >= prime p".into())
    })?;
    if x == Fp256::ZERO && y == Fp256::ZERO {
        return Err(SwError::InvalidStateError("VAPID P-256 point cannot be infinity".into()));
    }
    if !P256Point::is_on_curve(x, y) {
        return Err(SwError::InvalidStateError(
            "VAPID P-256 public key point is not on curve secp256r1".into(),
        ));
    }
    let mut arr = [0u8; 65];
    arr.copy_from_slice(bytes);
    Ok(arr)
}

/// Validated VAPID P-256 uncompressed public key (`applicationServerKey`, RFC 8292).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct VapidKey {
    bytes: [u8; 65],
}

impl VapidKey {
    /// Constructs a [`VapidKey`] from raw 65-byte uncompressed SEC1 P-256 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SwError> {
        let validated = validate_p256_uncompressed_point(bytes)?;
        Ok(Self { bytes: validated })
    }

    /// Constructs a [`VapidKey`] from an unpadded (or padded) Base64URL string.
    pub fn from_base64url(encoded: &str) -> Result<Self, SwError> {
        let raw = base64url_decode(encoded)?;
        Self::from_bytes(&raw)
    }

    /// Returns the standard NIST P-256 generator point $G$ as a valid [`VapidKey`] (useful for tests).
    pub fn p256_generator() -> Self {
        Self { bytes: P256Point::GENERATOR.to_uncompressed_sec1() }
    }

    /// Derives a valid on-curve P-256 public key from a non-zero 64-bit scalar (`[k]G`).
    pub fn from_test_scalar(scalar: u64) -> Self {
        Self { bytes: P256Point::scalar_mul_generator(scalar).to_uncompressed_sec1() }
    }

    /// Returns the raw 65-byte uncompressed SEC1 encoding (`0x04 || X || Y`).
    pub fn as_bytes(&self) -> &[u8; 65] {
        &self.bytes
    }

    /// Returns the unpadded Base64URL encoding of this VAPID public key.
    pub fn to_base64url(&self) -> String {
        base64url_encode(&self.bytes)
    }
}

// =============================================================================
// W3C Push API (`PushManager`, `PushSubscription`, `PushMessageData`)
// =============================================================================

/// W3C `PermissionState` for Push notifications.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PushPermissionState {
    #[default]
    Prompt,
    Granted,
    Denied,
}

impl PushPermissionState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Granted => "granted",
            Self::Denied => "denied",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Prompt => 0,
            Self::Granted => 1,
            Self::Denied => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Granted,
            2 => Self::Denied,
            _ => Self::Prompt,
        }
    }
}

/// W3C `PushEncryptionKeyName` (`"p256dh"` or `"auth"`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PushEncryptionKeyName {
    P256dh,
    Auth,
}

impl PushEncryptionKeyName {
    pub fn parse(s: &str) -> Result<Self, SwError> {
        match s {
            "p256dh" => Ok(Self::P256dh),
            "auth" => Ok(Self::Auth),
            other => Err(SwError::TypeError(format!(
                "invalid PushEncryptionKeyName '{other}' (expected 'p256dh' or 'auth')"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P256dh => "p256dh",
            Self::Auth => "auth",
        }
    }
}

/// W3C `PushSubscriptionOptionsInit`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PushSubscriptionOptions {
    pub user_visible_only: bool,
    pub application_server_key: Option<VapidKey>,
}

impl Default for PushSubscriptionOptions {
    fn default() -> Self {
        Self { user_visible_only: true, application_server_key: None }
    }
}

/// W3C `PushSubscription` bound to a Service Worker registration scope.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PushSubscription {
    pub scope: String,
    pub origin: String,
    pub endpoint: String,
    pub expiration_time_ms: Option<u64>,
    pub options: PushSubscriptionOptions,
    /// Client's 65-byte uncompressed P-256 Diffie-Hellman public key (`p256dh`).
    pub p256dh_key: [u8; 65],
    /// Client's 16-byte authentication secret (`auth`).
    pub auth_secret: [u8; 16],
    pub created_at_ms: u64,
    pub silent_push_violations: u32,
}

impl PushSubscription {
    /// Returns `true` if this subscription has expired at `now_ms`.
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expiration_time_ms.is_some_and(|exp| now_ms >= exp)
    }

    /// W3C `PushSubscription.prototype.getKey(name)`.
    pub fn get_key(&self, name: PushEncryptionKeyName) -> &[u8] {
        match name {
            PushEncryptionKeyName::P256dh => &self.p256dh_key,
            PushEncryptionKeyName::Auth => &self.auth_secret,
        }
    }

    /// Returns Base64URL-encoded key material for `PushSubscription.toJSON()`.
    pub fn to_json_fields(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert("endpoint".into(), self.endpoint.clone());
        map.insert(
            "expirationTime".into(),
            self.expiration_time_ms
                .map_or_else(|| "null".into(), |t| t.to_string()),
        );
        map.insert("keys.p256dh".into(), base64url_encode(&self.p256dh_key));
        map.insert("keys.auth".into(), base64url_encode(&self.auth_secret));
        map
    }
}

/// W3C `PushMessageData` payload accessor.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PushMessageData {
    bytes: Vec<u8>,
}

impl PushMessageData {
    /// Creates a `PushMessageData` from raw payload bytes (enforcing RFC 8291 4 KiB ceiling).
    pub fn new(bytes: Vec<u8>) -> Result<Self, SwError> {
        if bytes.len() > MAX_PUSH_PAYLOAD_BYTES {
            return Err(SwError::TypeError(format!(
                "push payload size {} exceeds maximum {} bytes",
                bytes.len(),
                MAX_PUSH_PAYLOAD_BYTES
            )));
        }
        Ok(Self { bytes })
    }

    /// `PushMessageData.prototype.bytes()` / `arrayBuffer()`.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `PushMessageData.prototype.text()` (UTF-8 lossy decode per Fetch/Push spec).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    /// `PushMessageData.prototype.blob()` length in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns `true` if payload is empty.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Dispatched Push event queued for delivery to a Service Worker's `onpush` handler.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PushEventRecord {
    pub scope: String,
    pub origin: String,
    pub endpoint: String,
    pub received_at_ms: u64,
    pub data: Option<PushMessageData>,
    pub requires_user_visible_notification: bool,
}

/// Policy configuration for [`PushManager`].
#[derive(Clone, Debug)]
pub struct PushManagerConfig {
    /// Push service base URL used to synthesize subscription endpoints.
    pub push_service_base_url: String,
    /// Default subscription TTL in milliseconds (`None` = no expiration).
    pub default_ttl_ms: Option<u64>,
    /// Whether `userVisibleOnly: true` is strictly required (Chromium/Firefox standard policy).
    pub require_user_visible_only: bool,
    /// Maximum silent-push violations before automatic subscription revocation.
    pub max_silent_push_violations: u32,
}

impl Default for PushManagerConfig {
    fn default() -> Self {
        Self {
            push_service_base_url: "https://push.nirvana.invalid/v1/sub".into(),
            default_ttl_ms: Some(DEFAULT_PUSH_SUBSCRIPTION_TTL_MS),
            require_user_visible_only: true,
            max_silent_push_violations: 3,
        }
    }
}

/// W3C `PushManager` managing push permissions, subscriptions, expiry, and event delivery.
#[derive(Clone, Debug)]
pub struct PushManager {
    config: PushManagerConfig,
    /// Per-origin permission state (`origin -> PushPermissionState`).
    permissions: BTreeMap<String, PushPermissionState>,
    /// Active subscriptions keyed by canonical Service Worker `scope`.
    subscriptions: BTreeMap<String, PushSubscription>,
    /// Monotonic subscription sequence counter for unique endpoint & key derivation.
    next_sub_seq: u64,
    /// Pending push events awaiting dispatch to Service Worker realms.
    pending_events: VecDeque<PushEventRecord>,
}

impl Default for PushManager {
    fn default() -> Self {
        Self::new(PushManagerConfig::default())
    }
}

impl PushManager {
    /// Creates a new [`PushManager`] with the given configuration.
    pub fn new(config: PushManagerConfig) -> Self {
        Self {
            config,
            permissions: BTreeMap::new(),
            subscriptions: BTreeMap::new(),
            next_sub_seq: 1,
            pending_events: VecDeque::new(),
        }
    }

    /// Sets the notification/push permission state for `origin`.
    pub fn set_permission(&mut self, origin: impl Into<String>, state: PushPermissionState) {
        self.permissions.insert(origin.into(), state);
    }

    /// W3C `PushManager.prototype.permissionState(options)`.
    pub fn permission_state(
        &self,
        origin: &str,
        options: &PushSubscriptionOptions,
    ) -> Result<PushPermissionState, SwError> {
        if self.config.require_user_visible_only && !options.user_visible_only {
            return Err(SwError::SecurityError(
                "userVisibleOnly must be true for Push subscriptions".into(),
            ));
        }
        Ok(self.permissions.get(origin).copied().unwrap_or(PushPermissionState::Prompt))
    }

    /// W3C `PushManager.prototype.subscribe(options)`.
    ///
    /// Enforces:
    /// - `userVisibleOnly` policy
    /// - Origin permission (`Granted` required)
    /// - Re-subscribing with identical options returns existing non-expired subscription
    /// - Re-subscribing with a different `applicationServerKey` fails with `InvalidStateError`
    pub fn subscribe(
        &mut self,
        scope: &str,
        origin: &str,
        options: PushSubscriptionOptions,
        now_ms: u64,
    ) -> Result<PushSubscription, SwError> {
        if self.config.require_user_visible_only && !options.user_visible_only {
            return Err(SwError::SecurityError(
                "PushManager.subscribe requires userVisibleOnly: true".into(),
            ));
        }
        let perm = self.permissions.get(origin).copied().unwrap_or(PushPermissionState::Prompt);
        if perm != PushPermissionState::Granted {
            return Err(SwError::SecurityError(format!(
                "push permission for '{origin}' is '{}' (must be 'granted')",
                perm.as_str()
            )));
        }

        // Check existing active subscription for this scope.
        if let Some(existing) = self.subscriptions.get(scope) {
            if !existing.is_expired(now_ms) {
                if existing.options.application_server_key != options.application_server_key {
                    return Err(SwError::InvalidStateError(
                        "a subscription with a different applicationServerKey already exists; unsubscribe first"
                            .into(),
                    ));
                }
                return Ok(existing.clone());
            }
            self.subscriptions.remove(scope);
        }

        let seq = self.next_sub_seq;
        self.next_sub_seq = self.next_sub_seq.wrapping_add(1);

        // Derive deterministic unique endpoint token, on-curve P-256 p256dh key, and 16B auth secret.
        let seed = fnv1a_64_pair(scope.as_bytes(), &seq.to_le_bytes());
        let token_bytes = [
            seed.to_le_bytes(),
            fnv1a_64_pair(origin.as_bytes(), &now_ms.to_le_bytes()).to_le_bytes(),
        ]
        .concat();
        let endpoint = format!(
            "{}/{}",
            self.config.push_service_base_url.trim_end_matches('/'),
            base64url_encode(&token_bytes)
        );

        let scalar = seed.max(2);
        let p256dh_key = P256Point::scalar_mul_generator(scalar).to_uncompressed_sec1();
        let mut auth_secret = [0u8; 16];
        let a1 = fnv1a_64_pair(b"auth1", &seed.to_le_bytes()).to_le_bytes();
        let a2 = fnv1a_64_pair(b"auth2", &now_ms.to_le_bytes()).to_le_bytes();
        auth_secret[0..8].copy_from_slice(&a1);
        auth_secret[8..16].copy_from_slice(&a2);

        let expiration_time_ms = self.config.default_ttl_ms.map(|ttl| now_ms.saturating_add(ttl));

        let sub = PushSubscription {
            scope: scope.to_string(),
            origin: origin.to_string(),
            endpoint,
            expiration_time_ms,
            options,
            p256dh_key,
            auth_secret,
            created_at_ms: now_ms,
            silent_push_violations: 0,
        };
        self.subscriptions.insert(scope.to_string(), sub.clone());
        Ok(sub)
    }

    /// W3C `PushManager.prototype.getSubscription()`.
    ///
    /// Automatically prunes and returns `None` if the stored subscription has expired.
    pub fn get_subscription(&mut self, scope: &str, now_ms: u64) -> Option<PushSubscription> {
        if let Some(sub) = self.subscriptions.get(scope) {
            if sub.is_expired(now_ms) {
                self.subscriptions.remove(scope);
                return None;
            }
            return Some(sub.clone());
        }
        None
    }

    /// W3C `PushSubscription.prototype.unsubscribe()`.
    pub fn unsubscribe(&mut self, scope: &str) -> bool {
        self.subscriptions.remove(scope).is_some()
    }

    /// Removes all expired subscriptions at `now_ms`, returning the count pruned.
    pub fn prune_expired(&mut self, now_ms: u64) -> usize {
        let before = self.subscriptions.len();
        self.subscriptions.retain(|_, sub| !sub.is_expired(now_ms));
        before - self.subscriptions.len()
    }

    /// Enqueues an incoming push message for `scope` if an active, non-expired subscription exists.
    pub fn deliver_push(
        &mut self,
        scope: &str,
        payload: Option<Vec<u8>>,
        now_ms: u64,
    ) -> Result<PushEventRecord, SwError> {
        let Some(sub) = self.subscriptions.get(scope) else {
            return Err(SwError::InvalidStateError(format!(
                "no active push subscription for scope '{scope}'"
            )));
        };
        if sub.is_expired(now_ms) {
            self.subscriptions.remove(scope);
            return Err(SwError::InvalidStateError(format!(
                "push subscription for scope '{scope}' has expired"
            )));
        }
        let data = match payload {
            Some(bytes) => Some(PushMessageData::new(bytes)?),
            None => None,
        };
        let record = PushEventRecord {
            scope: sub.scope.clone(),
            origin: sub.origin.clone(),
            endpoint: sub.endpoint.clone(),
            received_at_ms: now_ms,
            data,
            requires_user_visible_notification: sub.options.user_visible_only,
        };
        self.pending_events.push_back(record.clone());
        Ok(record)
    }

    /// Records whether a Service Worker `onpush` handler displayed a user-visible notification.
    ///
    /// If `showed_notification == false` and violations reach `max_silent_push_violations`,
    /// the subscription is automatically revoked and `Ok(true)` (revoked) is returned.
    pub fn record_push_visibility(
        &mut self,
        scope: &str,
        showed_notification: bool,
    ) -> Result<bool, SwError> {
        let Some(sub) = self.subscriptions.get_mut(scope) else {
            return Ok(false);
        };
        if !sub.options.user_visible_only {
            return Ok(false);
        }
        if showed_notification {
            sub.silent_push_violations = 0;
            return Ok(false);
        }
        sub.silent_push_violations += 1;
        if sub.silent_push_violations >= self.config.max_silent_push_violations {
            self.subscriptions.remove(scope);
            return Ok(true);
        }
        Ok(false)
    }

    /// Pops the next pending [`PushEventRecord`] for dispatch.
    pub fn pop_pending_event(&mut self) -> Option<PushEventRecord> {
        self.pending_events.pop_front()
    }

    /// Returns the number of active subscriptions across all scopes.
    pub fn subscription_count(&self) -> usize {
        self.subscriptions.len()
    }

    /// Clears all subscriptions, permissions, and queued push events for `origin`.
    pub fn clear_origin(&mut self, origin: &str) -> usize {
        let before = self.subscriptions.len();
        self.subscriptions.retain(|_, s| s.origin != origin);
        self.permissions.remove(origin);
        self.pending_events.retain(|e| e.origin != origin);
        before - self.subscriptions.len()
    }

    fn encode_into(&self, w: &mut BinWriter) {
        w.u64(self.next_sub_seq);
        w.u32(self.permissions.len() as u32);
        for (origin, perm) in &self.permissions {
            w.str(origin);
            w.u8(perm.to_u8());
        }
        w.u32(self.subscriptions.len() as u32);
        for sub in self.subscriptions.values() {
            w.str(&sub.scope);
            w.str(&sub.origin);
            w.str(&sub.endpoint);
            w.bool(sub.expiration_time_ms.is_some());
            w.u64(sub.expiration_time_ms.unwrap_or(0));
            w.bool(sub.options.user_visible_only);
            match &sub.options.application_server_key {
                Some(k) => {
                    w.bool(true);
                    w.bytes(k.as_bytes());
                }
                None => w.bool(false),
            }
            w.bytes(&sub.p256dh_key);
            w.bytes(&sub.auth_secret);
            w.u64(sub.created_at_ms);
            w.u32(sub.silent_push_violations);
        }
    }

    fn decode_from(&mut self, r: &mut BinReader<'_>) -> Result<(), SwError> {
        self.next_sub_seq = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
        let pcount = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
        self.permissions.clear();
        for _ in 0..pcount {
            let origin = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let state = PushPermissionState::from_u8(
                r.u8().map_err(|e| SwError::InvalidStateError(e.to_string()))?,
            );
            self.permissions.insert(origin, state);
        }
        let scount = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
        self.subscriptions.clear();
        for _ in 0..scount {
            let scope = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let origin = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let endpoint = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let has_exp = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let exp_val = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let user_visible_only = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let has_vapid = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let application_server_key = if has_vapid {
                let raw = r.bytes().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
                Some(VapidKey::from_bytes(raw)?)
            } else {
                None
            };
            let p256dh_vec = r.bytes().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let p256dh_key = validate_p256_uncompressed_point(p256dh_vec)?;
            let auth_vec = r.bytes().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            if auth_vec.len() != 16 {
                return Err(SwError::InvalidStateError("corrupt auth_secret length".into()));
            }
            let mut auth_secret = [0u8; 16];
            auth_secret.copy_from_slice(auth_vec);
            let created_at_ms = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let silent_push_violations =
                r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let sub = PushSubscription {
                scope: scope.clone(),
                origin,
                endpoint,
                expiration_time_ms: if has_exp { Some(exp_val) } else { None },
                options: PushSubscriptionOptions { user_visible_only, application_server_key },
                p256dh_key,
                auth_secret,
                created_at_ms,
                silent_push_violations,
            };
            self.subscriptions.insert(scope, sub);
        }
        Ok(())
    }
}

// =============================================================================
// W3C Background Sync (`SyncManager`, Tag Deduplication, Exponential Backoff)
// =============================================================================

/// Lifecycle state of a one-shot Background Sync registration.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SyncState {
    Pending,
    Firing,
    WaitingRetry,
    Succeeded,
    Failed,
}

impl SyncState {
    fn to_u8(self) -> u8 {
        match self {
            Self::Pending => 0,
            Self::Firing => 1,
            Self::WaitingRetry => 2,
            Self::Succeeded => 3,
            Self::Failed => 4,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Firing,
            2 => Self::WaitingRetry,
            3 => Self::Succeeded,
            4 => Self::Failed,
            _ => Self::Pending,
        }
    }
}

/// Configuration for [`SyncManager`] exponential backoff and retry limits.
#[derive(Clone, Copy, Debug)]
pub struct SyncConfig {
    pub max_attempts: u32,
    pub base_backoff_ms: u64,
    pub max_backoff_ms: u64,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_SYNC_MAX_ATTEMPTS,
            base_backoff_ms: DEFAULT_SYNC_BASE_BACKOFF_MS,
            max_backoff_ms: DEFAULT_SYNC_MAX_BACKOFF_MS,
        }
    }
}

/// A registered one-shot Background Sync task.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SyncRegistration {
    pub scope: String,
    pub origin: String,
    pub tag: String,
    pub registered_at_ms: u64,
    pub attempts: u32,
    pub max_attempts: u32,
    pub next_retry_at_ms: u64,
    pub state: SyncState,
    pub last_error: Option<String>,
}

/// Dispatched `SyncEvent` payload delivered to `ServiceWorkerGlobalScope.onsync`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SyncEventRecord {
    pub scope: String,
    pub origin: String,
    pub tag: String,
    /// W3C `SyncEvent.lastChance`: `true` if this is the final retry attempt.
    pub last_chance: bool,
    pub attempt: u32,
}

/// W3C `SyncManager` with tag deduplication and exponential backoff retry queue.
#[derive(Clone, Debug)]
pub struct SyncManager {
    config: SyncConfig,
    /// Active registrations keyed by `(scope, tag)`.
    registrations: BTreeMap<(String, String), SyncRegistration>,
}

impl Default for SyncManager {
    fn default() -> Self {
        Self::new(SyncConfig::default())
    }
}

impl SyncManager {
    /// Creates a new [`SyncManager`].
    pub fn new(config: SyncConfig) -> Self {
        Self { config, registrations: BTreeMap::new() }
    }

    /// Computes exponential backoff delay for `failed_attempts` (`1`-indexed):
    /// `min(max_backoff_ms, base_backoff_ms * 2^(failed_attempts - 1))`.
    pub fn compute_backoff_ms(&self, failed_attempts: u32) -> u64 {
        let shift = failed_attempts.saturating_sub(1).min(30);
        let mult = 1u64 << shift;
        self.config
            .base_backoff_ms
            .saturating_mul(mult)
            .min(self.config.max_backoff_ms)
    }

    /// W3C `SyncManager.prototype.register(tag)`.
    ///
    /// Deduplicates by `(scope, tag)`: if an active registration (`Pending`, `Firing`, or
    /// `WaitingRetry`) already exists for `(scope, tag)`, returns `Ok(false)` without
    /// creating a duplicate entry. Returns `Ok(true)` if newly registered.
    pub fn register(
        &mut self,
        scope: &str,
        origin: &str,
        tag: &str,
        now_ms: u64,
    ) -> Result<bool, SwError> {
        if tag.is_empty() {
            return Err(SwError::TypeError("SyncManager.register tag must not be empty".into()));
        }
        let key = (scope.to_string(), tag.to_string());
        if let Some(existing) = self.registrations.get(&key)
            && matches!(
                existing.state,
                SyncState::Pending | SyncState::Firing | SyncState::WaitingRetry
            )
        {
            return Ok(false);
        }
        let reg = SyncRegistration {
            scope: scope.to_string(),
            origin: origin.to_string(),
            tag: tag.to_string(),
            registered_at_ms: now_ms,
            attempts: 0,
            max_attempts: self.config.max_attempts.max(1),
            next_retry_at_ms: now_ms,
            state: SyncState::Pending,
            last_error: None,
        };
        self.registrations.insert(key, reg);
        Ok(true)
    }

    /// W3C `SyncManager.prototype.getTags()` for `scope`.
    pub fn get_tags(&self, scope: &str) -> Vec<String> {
        self.registrations
            .values()
            .filter(|r| {
                r.scope == scope
                    && matches!(
                        r.state,
                        SyncState::Pending | SyncState::Firing | SyncState::WaitingRetry
                    )
            })
            .map(|r| r.tag.clone())
            .collect()
    }

    /// Polls all due registrations ready to fire at `now_ms` when `is_online == true`,
    /// transitioning them to [`SyncState::Firing`] and returning [`SyncEventRecord`]s.
    pub fn poll_due(&mut self, now_ms: u64, is_online: bool) -> Vec<SyncEventRecord> {
        if !is_online {
            return Vec::new();
        }
        let mut events = Vec::new();
        for reg in self.registrations.values_mut() {
            if matches!(reg.state, SyncState::Pending | SyncState::WaitingRetry)
                && now_ms >= reg.next_retry_at_ms
            {
                reg.attempts += 1;
                reg.state = SyncState::Firing;
                let last_chance = reg.attempts >= reg.max_attempts;
                events.push(SyncEventRecord {
                    scope: reg.scope.clone(),
                    origin: reg.origin.clone(),
                    tag: reg.tag.clone(),
                    last_chance,
                    attempt: reg.attempts,
                });
            }
        }
        events
    }

    /// Marks a firing sync registration as succeeded and removes it from the active queue.
    pub fn mark_succeeded(&mut self, scope: &str, tag: &str) -> bool {
        self.registrations.remove(&(scope.to_string(), tag.to_string())).is_some()
    }

    /// Marks a firing sync registration as failed.
    ///
    /// If retries remain (`attempts < max_attempts`), schedules exponential backoff in
    /// [`SyncState::WaitingRetry`] and returns `Some(next_retry_at_ms)`. Otherwise marks
    /// permanently failed, removes it from active tags, and returns `None`.
    pub fn mark_failed(
        &mut self,
        scope: &str,
        tag: &str,
        error: impl Into<String>,
        now_ms: u64,
    ) -> Option<u64> {
        let key = (scope.to_string(), tag.to_string());
        let backoff_ms = {
            let reg = self.registrations.get(&key)?;
            if reg.attempts >= reg.max_attempts {
                let err_str = error.into();
                if let Some(r) = self.registrations.get_mut(&key) {
                    r.state = SyncState::Failed;
                    r.last_error = Some(err_str);
                }
                return None;
            }
            self.compute_backoff_ms(reg.attempts)
        };
        let next_at = now_ms.saturating_add(backoff_ms);
        if let Some(reg) = self.registrations.get_mut(&key) {
            reg.state = SyncState::WaitingRetry;
            reg.next_retry_at_ms = next_at;
            reg.last_error = Some(error.into());
        }
        Some(next_at)
    }

    /// Inspects a registration by `(scope, tag)`.
    pub fn get_registration(&self, scope: &str, tag: &str) -> Option<&SyncRegistration> {
        self.registrations.get(&(scope.to_string(), tag.to_string()))
    }

    /// Clears all sync registrations for `origin`.
    pub fn clear_origin(&mut self, origin: &str) -> usize {
        let before = self.registrations.len();
        self.registrations.retain(|_, r| r.origin != origin);
        before - self.registrations.len()
    }

    fn encode_into(&self, w: &mut BinWriter) {
        w.u32(self.registrations.len() as u32);
        for reg in self.registrations.values() {
            w.str(&reg.scope);
            w.str(&reg.origin);
            w.str(&reg.tag);
            w.u64(reg.registered_at_ms);
            w.u32(reg.attempts);
            w.u32(reg.max_attempts);
            w.u64(reg.next_retry_at_ms);
            w.u8(reg.state.to_u8());
            match &reg.last_error {
                Some(e) => {
                    w.bool(true);
                    w.str(e);
                }
                None => w.bool(false),
            }
        }
    }

    fn decode_from(&mut self, r: &mut BinReader<'_>) -> Result<(), SwError> {
        let count = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
        self.registrations.clear();
        for _ in 0..count {
            let scope = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let origin = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let tag = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let registered_at_ms = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let attempts = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let max_attempts = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let next_retry_at_ms = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let state = SyncState::from_u8(
                r.u8().map_err(|e| SwError::InvalidStateError(e.to_string()))?,
            );
            let has_err = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let last_error = if has_err {
                Some(r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?)
            } else {
                None
            };
            let key = (scope.clone(), tag.clone());
            self.registrations.insert(
                key,
                SyncRegistration {
                    scope,
                    origin,
                    tag,
                    registered_at_ms,
                    attempts,
                    max_attempts,
                    next_retry_at_ms,
                    state,
                    last_error,
                },
            );
        }
        Ok(())
    }
}

// =============================================================================
// W3C Periodic Background Sync (`PeriodicSyncManager`, `minInterval`, Budget)
// =============================================================================

/// Budget and throttling configuration for [`PeriodicSyncManager`].
#[derive(Clone, Copy, Debug)]
pub struct PeriodicSyncConfig {
    /// Minimum allowed interval enforced by the user agent (default 12 hours).
    pub min_platform_interval_ms: u64,
    /// Minimum site engagement score (`0.0..=100.0`) required to register/fire periodic sync.
    pub min_engagement_score: f64,
    /// Sliding budget window length in milliseconds (default 24 hours).
    pub budget_window_ms: u64,
    /// Maximum periodic sync firings allowed per origin within `budget_window_ms`.
    pub max_fires_per_window: u32,
}

impl Default for PeriodicSyncConfig {
    fn default() -> Self {
        Self {
            min_platform_interval_ms: DEFAULT_MIN_PERIODIC_INTERVAL_MS,
            min_engagement_score: 10.0,
            budget_window_ms: DEFAULT_PERIODIC_BUDGET_WINDOW_MS,
            max_fires_per_window: DEFAULT_PERIODIC_MAX_FIRES_PER_WINDOW,
        }
    }
}

/// Per-origin engagement score and sliding-window firing budget.
#[derive(Clone, Debug)]
pub struct PeriodicSyncBudget {
    /// Site engagement score in `0.0..=100.0`.
    pub engagement_score: f64,
    /// Timestamps (ms) of recent periodic sync fires within the sliding window.
    pub fire_timestamps_ms: VecDeque<u64>,
}

impl Default for PeriodicSyncBudget {
    fn default() -> Self {
        Self { engagement_score: 0.0, fire_timestamps_ms: VecDeque::new() }
    }
}

impl PeriodicSyncBudget {
    fn prune_window(&mut self, now_ms: u64, window_ms: u64) {
        let cutoff = now_ms.saturating_sub(window_ms);
        while let Some(&ts) = self.fire_timestamps_ms.front() {
            if ts <= cutoff {
                self.fire_timestamps_ms.pop_front();
            } else {
                break;
            }
        }
    }
}

/// A registered Periodic Background Sync task.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PeriodicSyncRegistration {
    pub scope: String,
    pub origin: String,
    pub tag: String,
    /// Requested `minInterval` from web application (milliseconds).
    pub requested_min_interval_ms: u64,
    /// Effective interval after platform floor + engagement scaling (milliseconds).
    pub effective_interval_ms: u64,
    pub registered_at_ms: u64,
    pub last_fired_at_ms: Option<u64>,
    pub next_fire_at_ms: u64,
    pub fire_count: u64,
}

/// Dispatched `PeriodicSyncEvent` record for `ServiceWorkerGlobalScope.onperiodicsync`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PeriodicSyncEventRecord {
    pub scope: String,
    pub origin: String,
    pub tag: String,
    pub fired_at_ms: u64,
    pub fire_count: u64,
}

/// W3C `PeriodicSyncManager` with `minInterval` enforcement and engagement budget throttling.
#[derive(Clone, Debug)]
pub struct PeriodicSyncManager {
    config: PeriodicSyncConfig,
    /// Per-origin engagement & firing budget.
    budgets: BTreeMap<String, PeriodicSyncBudget>,
    /// Active periodic sync registrations keyed by `(scope, tag)`.
    registrations: BTreeMap<(String, String), PeriodicSyncRegistration>,
}

impl Default for PeriodicSyncManager {
    fn default() -> Self {
        Self::new(PeriodicSyncConfig::default())
    }
}

impl PeriodicSyncManager {
    /// Creates a new [`PeriodicSyncManager`].
    pub fn new(config: PeriodicSyncConfig) -> Self {
        Self { config, budgets: BTreeMap::new(), registrations: BTreeMap::new() }
    }

    /// Sets the site engagement score (`0.0..=100.0`) for `origin`.
    pub fn set_engagement_score(&mut self, origin: impl Into<String>, score: f64) {
        let clamped = score.clamp(0.0, 100.0);
        self.budgets.entry(origin.into()).or_default().engagement_score = clamped;
    }

    /// Computes the effective interval for an origin given `requested_min_interval_ms`:
    /// - Always `>= config.min_platform_interval_ms`
    /// - Scaled up for lower site engagement (`score >= 80` => `1x`, `score >= 40` => `2x`, else `4x`).
    pub fn compute_effective_interval_ms(
        &self,
        origin: &str,
        requested_min_interval_ms: u64,
    ) -> u64 {
        let base = requested_min_interval_ms.max(self.config.min_platform_interval_ms);
        let score = self.budgets.get(origin).map_or(0.0, |b| b.engagement_score);
        let multiplier = if score >= 80.0 {
            1u64
        } else if score >= 40.0 {
            2u64
        } else {
            4u64
        };
        base.saturating_mul(multiplier)
    }

    /// W3C `PeriodicSyncManager.prototype.register(tag, { minInterval })`.
    pub fn register(
        &mut self,
        scope: &str,
        origin: &str,
        tag: &str,
        min_interval_ms: u64,
        now_ms: u64,
    ) -> Result<PeriodicSyncRegistration, SwError> {
        if tag.is_empty() {
            return Err(SwError::TypeError(
                "PeriodicSyncManager.register tag must not be empty".into(),
            ));
        }
        let score = self.budgets.get(origin).map_or(0.0, |b| b.engagement_score);
        if score < self.config.min_engagement_score {
            return Err(SwError::SecurityError(format!(
                "origin '{origin}' engagement score ({score:.1}) is below periodic sync minimum ({:.1})",
                self.config.min_engagement_score
            )));
        }

        let effective = self.compute_effective_interval_ms(origin, min_interval_ms);
        let key = (scope.to_string(), tag.to_string());

        if let Some(existing) = self.registrations.get_mut(&key) {
            existing.requested_min_interval_ms = min_interval_ms;
            existing.effective_interval_ms = effective;
            let anchor = existing.last_fired_at_ms.unwrap_or(existing.registered_at_ms);
            existing.next_fire_at_ms = anchor.saturating_add(effective);
            return Ok(existing.clone());
        }

        let reg = PeriodicSyncRegistration {
            scope: scope.to_string(),
            origin: origin.to_string(),
            tag: tag.to_string(),
            requested_min_interval_ms: min_interval_ms,
            effective_interval_ms: effective,
            registered_at_ms: now_ms,
            last_fired_at_ms: None,
            next_fire_at_ms: now_ms.saturating_add(effective),
            fire_count: 0,
        };
        self.registrations.insert(key, reg.clone());
        Ok(reg)
    }

    /// W3C `PeriodicSyncManager.prototype.unregister(tag)`.
    pub fn unregister(&mut self, scope: &str, tag: &str) -> bool {
        self.registrations.remove(&(scope.to_string(), tag.to_string())).is_some()
    }

    /// W3C `PeriodicSyncManager.prototype.getTags()` for `scope`.
    pub fn get_tags(&self, scope: &str) -> Vec<String> {
        self.registrations
            .values()
            .filter(|r| r.scope == scope)
            .map(|r| r.tag.clone())
            .collect()
    }

    /// Returns the remaining firing budget for `origin` at `now_ms`.
    pub fn remaining_budget(&mut self, origin: &str, now_ms: u64) -> u32 {
        let budget = self.budgets.entry(origin.to_string()).or_default();
        budget.prune_window(now_ms, self.config.budget_window_ms);
        self.config
            .max_fires_per_window
            .saturating_sub(budget.fire_timestamps_ms.len() as u32)
    }

    /// Polls all periodic sync registrations that are due at `now_ms` (when `is_online == true`)
    /// and permitted by their origin's engagement score and sliding-window budget.
    pub fn poll_due(&mut self, now_ms: u64, is_online: bool) -> Vec<PeriodicSyncEventRecord> {
        if !is_online {
            return Vec::new();
        }
        let mut events = Vec::new();
        let keys: Vec<(String, String)> = self.registrations.keys().cloned().collect();
        for key in keys {
            let Some(reg) = self.registrations.get(&key) else {
                continue;
            };
            if now_ms < reg.next_fire_at_ms {
                continue;
            }
            let origin = reg.origin.clone();
            let budget = self.budgets.entry(origin.clone()).or_default();
            if budget.engagement_score < self.config.min_engagement_score {
                continue;
            }
            budget.prune_window(now_ms, self.config.budget_window_ms);
            if budget.fire_timestamps_ms.len() as u32 >= self.config.max_fires_per_window {
                continue;
            }
            budget.fire_timestamps_ms.push_back(now_ms);

            let effective =
                self.compute_effective_interval_ms(&origin, reg.requested_min_interval_ms);
            if let Some(r) = self.registrations.get_mut(&key) {
                r.last_fired_at_ms = Some(now_ms);
                r.effective_interval_ms = effective;
                r.next_fire_at_ms = now_ms.saturating_add(effective);
                r.fire_count += 1;
                events.push(PeriodicSyncEventRecord {
                    scope: r.scope.clone(),
                    origin: r.origin.clone(),
                    tag: r.tag.clone(),
                    fired_at_ms: now_ms,
                    fire_count: r.fire_count,
                });
            }
        }
        events
    }

    /// Inspects a registration by `(scope, tag)`.
    pub fn get_registration(&self, scope: &str, tag: &str) -> Option<&PeriodicSyncRegistration> {
        self.registrations.get(&(scope.to_string(), tag.to_string()))
    }

    /// Clears all periodic sync registrations and budgets for `origin`.
    pub fn clear_origin(&mut self, origin: &str) -> usize {
        let before = self.registrations.len();
        self.registrations.retain(|_, r| r.origin != origin);
        self.budgets.remove(origin);
        before - self.registrations.len()
    }

    fn encode_into(&self, w: &mut BinWriter) {
        w.u32(self.budgets.len() as u32);
        for (origin, b) in &self.budgets {
            w.str(origin);
            w.u64(b.engagement_score.to_bits());
            w.u32(b.fire_timestamps_ms.len() as u32);
            for &ts in &b.fire_timestamps_ms {
                w.u64(ts);
            }
        }
        w.u32(self.registrations.len() as u32);
        for reg in self.registrations.values() {
            w.str(&reg.scope);
            w.str(&reg.origin);
            w.str(&reg.tag);
            w.u64(reg.requested_min_interval_ms);
            w.u64(reg.effective_interval_ms);
            w.u64(reg.registered_at_ms);
            w.bool(reg.last_fired_at_ms.is_some());
            w.u64(reg.last_fired_at_ms.unwrap_or(0));
            w.u64(reg.next_fire_at_ms);
            w.u64(reg.fire_count);
        }
    }

    fn decode_from(&mut self, r: &mut BinReader<'_>) -> Result<(), SwError> {
        let bcount = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
        self.budgets.clear();
        for _ in 0..bcount {
            let origin = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let score = f64::from_bits(r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?);
            let tcount = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
            let mut ts = VecDeque::with_capacity(tcount);
            for _ in 0..tcount {
                ts.push_back(r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?);
            }
            self.budgets.insert(origin, PeriodicSyncBudget { engagement_score: score, fire_timestamps_ms: ts });
        }
        let rcount = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
        self.registrations.clear();
        for _ in 0..rcount {
            let scope = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let origin = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let tag = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let requested_min_interval_ms = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let effective_interval_ms = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let registered_at_ms = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let has_last = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let last_val = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let next_fire_at_ms = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let fire_count = r.u64().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let key = (scope.clone(), tag.clone());
            self.registrations.insert(
                key,
                PeriodicSyncRegistration {
                    scope,
                    origin,
                    tag,
                    requested_min_interval_ms,
                    effective_interval_ms,
                    registered_at_ms,
                    last_fired_at_ms: if has_last { Some(last_val) } else { None },
                    next_fire_at_ms,
                    fire_count,
                },
            );
        }
        Ok(())
    }
}

// =============================================================================
// W3C Navigation Preload (`NavigationPreloadManager`)
// =============================================================================

/// Validates an HTTP header field-value per RFC 9110 §5.5 / Fetch ByteString rules
/// for `NavigationPreloadManager.setHeaderValue(value)`.
pub fn validate_preload_header_value(value: &str) -> Result<(), SwError> {
    if value.len() > 4096 {
        return Err(SwError::TypeError(
            "NavigationPreload header value exceeds 4096 bytes".into(),
        ));
    }
    for b in value.bytes() {
        // Reject NUL, CR, LF, and non-HTAB C0 controls / DEL.
        if b == 0x00 || b == b'\r' || b == b'\n' || (b < 0x20 && b != b'\t') || b == 0x7F {
            return Err(SwError::TypeError(format!(
                "invalid HTTP header byte 0x{b:02x} in NavigationPreload headerValue"
            )));
        }
    }
    Ok(())
}

/// Preloaded HTTP response delivered to `FetchEvent.preloadResponse`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PreloadResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Lifecycle state of an in-flight navigation preload request.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum NavigationPreloadStatus {
    Pending,
    Resolved(PreloadResponse),
    Failed(String),
    Cancelled,
}

/// Handle representing `FetchEvent.preloadResponse` for a single navigation fetch.
#[derive(Clone, Debug)]
pub struct NavigationPreloadHandle {
    pub request_id: u64,
    pub scope: String,
    pub url: String,
    state: Arc<Mutex<NavigationPreloadStatus>>,
}

impl NavigationPreloadHandle {
    fn new(request_id: u64, scope: String, url: String) -> Self {
        Self {
            request_id,
            scope,
            url,
            state: Arc::new(Mutex::new(NavigationPreloadStatus::Pending)),
        }
    }

    /// Resolves the preload request with a network response.
    pub fn resolve(&self, response: PreloadResponse) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*st, NavigationPreloadStatus::Pending) {
            *st = NavigationPreloadStatus::Resolved(response);
            true
        } else {
            false
        }
    }

    /// Fails the preload request with a network error message.
    pub fn fail(&self, error: impl Into<String>) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*st, NavigationPreloadStatus::Pending) {
            *st = NavigationPreloadStatus::Failed(error.into());
            true
        } else {
            false
        }
    }

    /// Cancels the in-flight preload request (e.g., when SW responds from CacheStorage).
    pub fn cancel(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*st, NavigationPreloadStatus::Pending) {
            *st = NavigationPreloadStatus::Cancelled;
            true
        } else {
            false
        }
    }

    /// Returns a snapshot of the current preload status.
    pub fn status(&self) -> NavigationPreloadStatus {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Prepared navigation preload plan produced when a navigation request enters an activated SW scope.
#[derive(Clone, Debug)]
pub struct NavigationPreloadPlan {
    pub handle: NavigationPreloadHandle,
    pub headers: Vec<(String, String)>,
}

/// W3C `NavigationPreloadManager` managing per-registration preload state,
/// `Service-Worker-Navigation-Preload` header injection, and in-flight preload handles.
#[derive(Clone, Debug, Default)]
pub struct NavigationPreloadManager {
    /// Per-scope preload state (`scope -> NavigationPreloadState`).
    states: BTreeMap<String, NavigationPreloadState>,
    /// Per-scope origin mapping for origin-scoped eviction.
    scope_origins: HashMap<String, String>,
    next_request_id: u64,
}

impl NavigationPreloadManager {
    /// Creates a new [`NavigationPreloadManager`].
    pub fn new() -> Self {
        Self { states: BTreeMap::new(), scope_origins: HashMap::new(), next_request_id: 1 }
    }

    /// Associates a scope with its owning origin (used by `clear_origin`).
    pub fn track_scope_origin(&mut self, scope: impl Into<String>, origin: impl Into<String>) {
        self.scope_origins.insert(scope.into(), origin.into());
    }

    /// W3C `NavigationPreloadManager.prototype.enable()` (requires an active worker per §4.5.1).
    pub fn enable(&mut self, scope: &str, has_active_worker: bool) -> Result<(), SwError> {
        if !has_active_worker {
            return Err(SwError::InvalidStateError(
                "NavigationPreloadManager.enable requires an active Service Worker".into(),
            ));
        }
        self.states.entry(scope.to_string()).or_default().enabled = true;
        Ok(())
    }

    /// W3C `NavigationPreloadManager.prototype.disable()` (requires an active worker per §4.5.2).
    pub fn disable(&mut self, scope: &str, has_active_worker: bool) -> Result<(), SwError> {
        if !has_active_worker {
            return Err(SwError::InvalidStateError(
                "NavigationPreloadManager.disable requires an active Service Worker".into(),
            ));
        }
        self.states.entry(scope.to_string()).or_default().enabled = false;
        Ok(())
    }

    /// W3C `NavigationPreloadManager.prototype.setHeaderValue(value)`.
    pub fn set_header_value(
        &mut self,
        scope: &str,
        value: &str,
        has_active_worker: bool,
    ) -> Result<(), SwError> {
        if !has_active_worker {
            return Err(SwError::InvalidStateError(
                "NavigationPreloadManager.setHeaderValue requires an active Service Worker".into(),
            ));
        }
        validate_preload_header_value(value)?;
        self.states.entry(scope.to_string()).or_default().header_value = value.to_string();
        Ok(())
    }

    /// W3C `NavigationPreloadManager.prototype.getState()`.
    pub fn get_state(&self, scope: &str) -> NavigationPreloadState {
        self.states.get(scope).cloned().unwrap_or_default()
    }

    /// Prepares a navigation preload request if navigation preload is enabled for `scope`.
    ///
    /// Clones `base_headers`, removes any pre-existing `Service-Worker-Navigation-Preload`
    /// header (case-insensitive), injects `(NAVIGATION_PRELOAD_HEADER_NAME, state.header_value)`,
    /// and returns a [`NavigationPreloadPlan`] containing the injected headers and a
    /// [`NavigationPreloadHandle`] for `FetchEvent.preloadResponse`.
    pub fn prepare_navigation_preload(
        &mut self,
        scope: &str,
        navigation_url: &str,
        base_headers: &[(String, String)],
    ) -> Option<NavigationPreloadPlan> {
        let state = self.states.get(scope)?;
        if !state.enabled {
            return None;
        }
        let mut headers: Vec<(String, String)> = base_headers
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case(NAVIGATION_PRELOAD_HEADER_NAME))
            .cloned()
            .collect();
        headers.push((NAVIGATION_PRELOAD_HEADER_NAME.to_string(), state.header_value.clone()));

        let req_id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let handle =
            NavigationPreloadHandle::new(req_id, scope.to_string(), navigation_url.to_string());
        Some(NavigationPreloadPlan { handle, headers })
    }

    /// Clears navigation preload state for a specific scope.
    pub fn clear_scope(&mut self, scope: &str) -> bool {
        self.scope_origins.remove(scope);
        self.states.remove(scope).is_some()
    }

    /// Clears navigation preload state for all scopes belonging to `origin`.
    pub fn clear_origin(&mut self, origin: &str) -> usize {
        let scopes: Vec<String> = self
            .scope_origins
            .iter()
            .filter(|(_, o)| o.as_str() == origin)
            .map(|(s, _)| s.clone())
            .collect();
        for s in &scopes {
            self.scope_origins.remove(s);
            self.states.remove(s);
        }
        scopes.len()
    }

    fn encode_into(&self, w: &mut BinWriter) {
        w.u32(self.states.len() as u32);
        for (scope, st) in &self.states {
            w.str(scope);
            w.str(self.scope_origins.get(scope).map_or("", String::as_str));
            w.bool(st.enabled);
            w.str(&st.header_value);
        }
    }

    fn decode_from(&mut self, r: &mut BinReader<'_>) -> Result<(), SwError> {
        let count = r.u32().map_err(|e| SwError::InvalidStateError(e.to_string()))? as usize;
        self.states.clear();
        self.scope_origins.clear();
        for _ in 0..count {
            let scope = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let origin = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let enabled = r.bool().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            let header_value = r.str().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
            if !origin.is_empty() {
                self.scope_origins.insert(scope.clone(), origin);
            }
            self.states.insert(scope, NavigationPreloadState { enabled, header_value });
        }
        Ok(())
    }
}

// =============================================================================
// Unified PushSyncHub & Atomic NSDB Persistence
// =============================================================================

/// Unified coordinator combining Push API, Background Sync, Periodic Background Sync,
/// and Navigation Preload with CRC-32 verified `NSDB` disk persistence.
#[derive(Clone, Debug)]
pub struct PushSyncHub {
    pub push: PushManager,
    pub sync: SyncManager,
    pub periodic_sync: PeriodicSyncManager,
    pub navigation_preload: NavigationPreloadManager,
    persistence_path: Option<PathBuf>,
}

impl Default for PushSyncHub {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl PushSyncHub {
    /// Creates an ephemeral in-memory [`PushSyncHub`].
    pub fn in_memory() -> Self {
        Self {
            push: PushManager::default(),
            sync: SyncManager::default(),
            periodic_sync: PeriodicSyncManager::default(),
            navigation_preload: NavigationPreloadManager::new(),
            persistence_path: None,
        }
    }

    /// Creates a disk-backed [`PushSyncHub`] persisting to `dir/push_sync.nsdb`, loading
    /// existing state if a verified snapshot is present.
    pub fn persistent(dir: impl AsRef<Path>) -> Result<Self, SwError> {
        let path = dir.as_ref().join("push_sync.nsdb");
        let mut hub = Self::in_memory();
        hub.persistence_path = Some(path.clone());
        if path.exists() {
            hub.load_from_file(&path)?;
        }
        Ok(hub)
    }

    /// Serializes the full state of all four managers into a binary snapshot payload.
    pub fn encode_snapshot(&self) -> Vec<u8> {
        let mut w = BinWriter::new();
        w.raw(PUSH_SYNC_SNAPSHOT_MAGIC);
        w.u16(PUSH_SYNC_SNAPSHOT_VERSION);
        self.push.encode_into(&mut w);
        self.sync.encode_into(&mut w);
        self.periodic_sync.encode_into(&mut w);
        self.navigation_preload.encode_into(&mut w);
        w.buf
    }

    /// Restores the state of all four managers from a binary snapshot payload.
    pub fn decode_snapshot(&mut self, data: &[u8]) -> Result<(), SwError> {
        if data.len() < 6 || &data[0..4] != PUSH_SYNC_SNAPSHOT_MAGIC {
            return Err(SwError::InvalidStateError(
                "invalid PushSyncHub snapshot magic (expected NSPS)".into(),
            ));
        }
        let mut r = BinReader::new(&data[4..]);
        let ver = r.u16().map_err(|e| SwError::InvalidStateError(e.to_string()))?;
        if ver != PUSH_SYNC_SNAPSHOT_VERSION {
            return Err(SwError::InvalidStateError(format!(
                "unsupported PushSyncHub snapshot version {ver}"
            )));
        }
        self.push.decode_from(&mut r)?;
        self.sync.decode_from(&mut r)?;
        self.periodic_sync.decode_from(&mut r)?;
        self.navigation_preload.decode_from(&mut r)?;
        Ok(())
    }

    /// Atomically persists the hub snapshot to disk (CRC-32 framed `NSDB`).
    pub fn save(&self) -> Result<(), SwError> {
        let Some(ref path) = self.persistence_path else {
            return Ok(());
        };
        let payload = self.encode_snapshot();
        write_atomic_snapshot(path, &payload)
            .map_err(|e| SwError::InvalidStateError(format!("save push_sync snapshot: {e}")))
    }

    /// Loads and verifies a snapshot from `path`.
    pub fn load_from_file(&mut self, path: &Path) -> Result<(), SwError> {
        let maybe_payload = read_verified_snapshot(path)
            .map_err(|e| SwError::InvalidStateError(format!("read push_sync snapshot: {e}")))?;
        if let Some(payload) = maybe_payload {
            self.decode_snapshot(&payload)?;
        }
        Ok(())
    }

    /// Clears all Push subscriptions, Sync tasks, Periodic Sync tasks, and Navigation Preload
    /// states for `origin` (Clear-Site-Data).
    pub fn clear_origin(&mut self, origin: &str) {
        self.push.clear_origin(origin);
        self.sync.clear_origin(origin);
        self.periodic_sync.clear_origin(origin);
        self.navigation_preload.clear_origin(origin);
    }
}

/// Deterministic 64-bit FNV-1a hash over two byte slices.
fn fnv1a_64_pair(a: &[u8], b: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in a.iter().chain(b.iter()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

// =============================================================================
// RFC 8292 VAPID Authorization Header & JWT Claims Validation
// =============================================================================

/// Maximum allowed VAPID JWT validity window per RFC 8292 §2 (24 hours in seconds).
pub const MAX_VAPID_JWT_LIFETIME_SECS: u64 = 24 * 60 * 60;

/// Parsed RFC 8292 `Authorization: vapid t=<jwt>, k=<base64url-p256>` header.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct VapidAuthHeader {
    pub jwt_header_json: String,
    pub jwt_claims_json: String,
    pub signature_bytes: Vec<u8>,
    pub public_key: VapidKey,
    pub audience: String,
    pub expiration_unix_secs: u64,
    pub subject: Option<String>,
}

/// Minimal zero-dependency JSON string/u64 field extractor for flat JWT header/claim objects.
fn extract_json_str_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    let rest = &json[idx + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let bytes = after_colon.as_bytes();
    let mut i = 1usize;
    let mut out = String::new();
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return Some(out),
            b'\\' if i + 1 < bytes.len() => {
                out.push(bytes[i + 1] as char);
                i += 2;
            }
            c => {
                out.push(c as char);
                i += 1;
            }
        }
    }
    None
}

fn extract_json_u64_field(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let idx = json.find(&needle)?;
    let rest = &json[idx + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let digits: String = after_colon.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Parses and validates an RFC 8292 `Authorization: vapid t=<jwt>, k=<pubkey>` header.
///
/// Checks:
/// - `vapid` scheme prefix and both `t=` and `k=` parameters
/// - `k=` is a valid uncompressed NIST P-256 public key on `secp256r1`
/// - `t=` has 3 base64url segments (`header.claims.sig`), 64-byte raw ES256 signature (`r || s`)
/// - JWT header specifies `"alg":"ES256"`
/// - JWT claims contain valid `aud` matching `expected_audience`, `exp` > `now_unix_secs` and
///   `<= now_unix_secs + 24h`, and optional `sub` starting with `mailto:` or `https://`
pub fn parse_and_validate_vapid_auth(
    auth_header: &str,
    expected_audience: &str,
    now_unix_secs: u64,
) -> Result<VapidAuthHeader, SwError> {
    let trimmed = auth_header.trim();
    let rest = trimmed
        .strip_prefix("vapid ")
        .or_else(|| trimmed.strip_prefix("Vapid "))
        .ok_or_else(|| SwError::SecurityError("Authorization header must use 'vapid' scheme".into()))?;

    let mut token_opt: Option<&str> = None;
    let mut key_opt: Option<&str> = None;
    for part in rest.split(',') {
        let kv = part.trim();
        if let Some(t) = kv.strip_prefix("t=") {
            token_opt = Some(t.trim());
        } else if let Some(k) = kv.strip_prefix("k=") {
            key_opt = Some(k.trim());
        }
    }

    let token = token_opt.ok_or_else(|| {
        SwError::SecurityError("VAPID Authorization header missing 't=' JWT parameter".into())
    })?;
    let key_b64 = key_opt.ok_or_else(|| {
        SwError::SecurityError("VAPID Authorization header missing 'k=' public key parameter".into())
    })?;

    let public_key = VapidKey::from_base64url(key_b64)?;

    let segments: Vec<&str> = token.split('.').collect();
    if segments.len() != 3 {
        return Err(SwError::SecurityError(
            "VAPID JWT must contain exactly 3 dot-separated segments".into(),
        ));
    }

    let header_bytes = base64url_decode(segments[0])?;
    let claims_bytes = base64url_decode(segments[1])?;
    let signature_bytes = base64url_decode(segments[2])?;

    if signature_bytes.len() != 64 {
        return Err(SwError::SecurityError(format!(
            "VAPID ES256 signature must be 64 bytes (r || s), got {}",
            signature_bytes.len()
        )));
    }

    let jwt_header_json = String::from_utf8(header_bytes)
        .map_err(|_| SwError::SecurityError("VAPID JWT header is not valid UTF-8".into()))?;
    let jwt_claims_json = String::from_utf8(claims_bytes)
        .map_err(|_| SwError::SecurityError("VAPID JWT claims are not valid UTF-8".into()))?;

    let alg = extract_json_str_field(&jwt_header_json, "alg").unwrap_or_default();
    if alg != "ES256" {
        return Err(SwError::SecurityError(format!(
            "VAPID JWT alg must be 'ES256', got '{alg}'"
        )));
    }

    let audience = extract_json_str_field(&jwt_claims_json, "aud").ok_or_else(|| {
        SwError::SecurityError("VAPID JWT claims missing required 'aud' field".into())
    })?;
    if audience != expected_audience {
        return Err(SwError::SecurityError(format!(
            "VAPID JWT 'aud' mismatch: expected '{expected_audience}', got '{audience}'"
        )));
    }

    let exp = extract_json_u64_field(&jwt_claims_json, "exp").ok_or_else(|| {
        SwError::SecurityError("VAPID JWT claims missing required 'exp' field".into())
    })?;
    if exp <= now_unix_secs {
        return Err(SwError::SecurityError("VAPID JWT has expired".into()));
    }
    if exp > now_unix_secs.saturating_add(MAX_VAPID_JWT_LIFETIME_SECS) {
        return Err(SwError::SecurityError(
            "VAPID JWT 'exp' exceeds RFC 8292 24-hour maximum lifetime".into(),
        ));
    }

    let subject = extract_json_str_field(&jwt_claims_json, "sub");
    if let Some(ref sub) = subject
        && !sub.starts_with("mailto:")
        && !sub.starts_with("https://")
    {
        return Err(SwError::SecurityError(format!(
            "VAPID JWT 'sub' must start with 'mailto:' or 'https://' (got '{sub}')"
        )));
    }

    Ok(VapidAuthHeader {
        jwt_header_json,
        jwt_claims_json,
        signature_bytes,
        public_key,
        audience,
        expiration_unix_secs: exp,
        subject,
    })
}

// =============================================================================
// RFC 8030 Web Push Delivery Headers, Topic Collapsing & Key Rotation
// =============================================================================

/// RFC 8030 §5.3 Push message urgency hint.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub enum PushUrgency {
    VeryLow,
    Low,
    #[default]
    Normal,
    High,
}

impl PushUrgency {
    pub fn parse(s: &str) -> Result<Self, SwError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "very-low" => Ok(Self::VeryLow),
            "low" => Ok(Self::Low),
            "normal" => Ok(Self::Normal),
            "high" => Ok(Self::High),
            other => Err(SwError::TypeError(format!("invalid Push Urgency header '{other}'"))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VeryLow => "very-low",
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
}

/// Validated RFC 8030 delivery metadata for an incoming Push message.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PushDeliveryHeaders {
    /// Time-to-live in seconds (RFC 8030 §5.2).
    pub ttl_secs: u32,
    /// Urgency hint (RFC 8030 §5.3).
    pub urgency: PushUrgency,
    /// Optional collapsing topic (max 32 URL-safe base64 chars, RFC 8030 §5.4).
    pub topic: Option<String>,
}

impl Default for PushDeliveryHeaders {
    fn default() -> Self {
        Self { ttl_secs: 2419200, urgency: PushUrgency::Normal, topic: None }
    }
}

impl PushDeliveryHeaders {
    /// Validates RFC 8030 `Topic` syntax (1..=32 URL-safe base64 characters).
    pub fn with_topic(mut self, topic: impl Into<String>) -> Result<Self, SwError> {
        let t = topic.into();
        if t.is_empty() || t.len() > 32 {
            return Err(SwError::TypeError(format!(
                "RFC 8030 Push Topic length must be 1..=32 (got {})",
                t.len()
            )));
        }
        if !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(SwError::TypeError(
                "RFC 8030 Push Topic must contain only URL-safe base64 characters".into(),
            ));
        }
        self.topic = Some(t);
        Ok(self)
    }
}

/// W3C `PushSubscriptionChangeEvent` emitted when a subscription's keys or endpoint rotate.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PushSubscriptionChangeEvent {
    pub scope: String,
    pub old_subscription: Option<PushSubscription>,
    pub new_subscription: Option<PushSubscription>,
}

impl PushManager {
    /// Rotates the active push subscription for `scope`, generating a fresh endpoint,
    /// new on-curve `p256dh` key, and new `auth` secret while preserving its `options`.
    pub fn rotate_subscription(
        &mut self,
        scope: &str,
        now_ms: u64,
    ) -> Result<PushSubscriptionChangeEvent, SwError> {
        let old = self.subscriptions.remove(scope).ok_or_else(|| {
            SwError::InvalidStateError(format!(
                "cannot rotate push subscription: no active subscription for '{scope}'"
            ))
        })?;
        let new_sub = self.subscribe(&old.scope, &old.origin, old.options.clone(), now_ms)?;
        Ok(PushSubscriptionChangeEvent {
            scope: scope.to_string(),
            old_subscription: Some(old),
            new_subscription: Some(new_sub),
        })
    }

    /// Delivers a Push message with RFC 8030 `TTL`, `Urgency`, `Topic` collapsing, and
    /// optional RFC 8292 VAPID authorization key verification.
    pub fn deliver_push_with_headers(
        &mut self,
        scope: &str,
        payload: Option<Vec<u8>>,
        headers: &PushDeliveryHeaders,
        vapid_auth: Option<&VapidAuthHeader>,
        now_ms: u64,
    ) -> Result<PushEventRecord, SwError> {
        let sub = self.subscriptions.get(scope).ok_or_else(|| {
            SwError::InvalidStateError(format!("no active push subscription for scope '{scope}'"))
        })?;
        if sub.is_expired(now_ms) {
            self.subscriptions.remove(scope);
            return Err(SwError::InvalidStateError(format!(
                "push subscription for scope '{scope}' has expired"
            )));
        }
        // If subscription is VAPID-restricted, verify incoming VAPID public key matches.
        if let Some(ref expected_key) = sub.options.application_server_key {
            let auth = vapid_auth.ok_or_else(|| {
                SwError::SecurityError(
                    "VAPID Authorization header required for VAPID-bound subscription".into(),
                )
            })?;
            if &auth.public_key != expected_key {
                return Err(SwError::SecurityError(
                    "VAPID public key does not match subscription applicationServerKey".into(),
                ));
            }
        }

        // RFC 8030 §5.4 Topic collapsing: if an older pending event for the same scope exists
        // and we have a topic, replace it (represented here by dropping any older queued event
        // for the same scope when topic is set and queue is non-empty).
        if headers.topic.is_some() {
            self.pending_events.retain(|e| e.scope != scope);
        }

        self.deliver_push(scope, payload, now_ms)
    }
}

// =============================================================================
// Network-Aware Unified Scheduler & Thread-Safe Wrapper
// =============================================================================

/// Current device network & power profile the push and sync scheduler runs under.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DeviceEnvironment {
    pub is_online: bool,
    pub is_metered: bool,
    pub low_battery_saver: bool,
}

impl Default for DeviceEnvironment {
    fn default() -> Self {
        Self { is_online: true, is_metered: false, low_battery_saver: false }
    }
}

/// Output of a single [`PushSyncHub::scheduler_tick`] pass.
#[derive(Clone, Debug, Default)]
pub struct SchedulerTickResult {
    pub push_events: Vec<PushEventRecord>,
    pub sync_events: Vec<SyncEventRecord>,
    pub periodic_sync_events: Vec<PeriodicSyncEventRecord>,
    pub expired_subscriptions_pruned: usize,
}

impl PushSyncHub {
    /// Runs one cooperative scheduling tick at `now_ms` under `env`:
    /// - Prunes expired push subscriptions
    /// - Drains pending push events
    /// - Polls due one-shot Background Sync events (whenever `env.is_online`)
    /// - Polls due Periodic Background Sync events (only when online, unmetered, and not in battery saver)
    pub fn scheduler_tick(&mut self, now_ms: u64, env: DeviceEnvironment) -> SchedulerTickResult {
        let expired_subscriptions_pruned = self.push.prune_expired(now_ms);

        let mut push_events = Vec::new();
        while let Some(ev) = self.push.pop_pending_event() {
            push_events.push(ev);
        }

        let sync_events = self.sync.poll_due(now_ms, env.is_online);

        let allow_periodic = env.is_online && !env.is_metered && !env.low_battery_saver;
        let periodic_sync_events = self.periodic_sync.poll_due(now_ms, allow_periodic);

        SchedulerTickResult {
            push_events,
            sync_events,
            periodic_sync_events,
            expired_subscriptions_pruned,
        }
    }
}

/// Thread-safe `Arc<Mutex<PushSyncHub>>` handle shared across browser UI, network, and SW threads.
#[derive(Clone, Debug)]
pub struct SharedPushSyncHub {
    inner: Arc<Mutex<PushSyncHub>>,
}

impl Default for SharedPushSyncHub {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl SharedPushSyncHub {
    /// Creates an ephemeral in-memory [`SharedPushSyncHub`].
    pub fn in_memory() -> Self {
        Self { inner: Arc::new(Mutex::new(PushSyncHub::in_memory())) }
    }

    /// Creates a disk-backed [`SharedPushSyncHub`] persisting under `dir`.
    pub fn persistent(dir: impl AsRef<Path>) -> Result<Self, SwError> {
        Ok(Self { inner: Arc::new(Mutex::new(PushSyncHub::persistent(dir)?)) })
    }

    /// Executes a closure with exclusive access to the underlying [`PushSyncHub`].
    pub fn with_hub<R>(&self, f: impl FnOnce(&mut PushSyncHub) -> R) -> R {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Persists the hub snapshot to disk.
    pub fn save(&self) -> Result<(), SwError> {
        self.with_hub(|h| h.save())
    }
}
