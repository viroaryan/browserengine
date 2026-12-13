//! Pure-Rust RFC 1035 DNS wire-format codec, RFC 9460 SVCB/HTTPS resource records,
//! and RFC 8484 DNS-over-HTTPS (DoH) resolver with TTL/negative SOA caching and
//! multi-upstream failover.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

// ============================================================================
// Constants & Limits
// ============================================================================

/// Maximum length of a single DNS label (RFC 1035 §2.3.4).
pub const MAX_LABEL_LEN: usize = 63;

/// Maximum wire length of a DNS domain name including root null byte (RFC 1035 §2.3.4).
pub const MAX_NAME_LEN: usize = 255;

/// Fixed DNS header size in bytes (RFC 1035 §4.1.1).
pub const DNS_HEADER_LEN: usize = 12;

/// Maximum compression pointer jumps allowed when decoding a single name.
const MAX_COMPRESSION_JUMPS: usize = 64;

/// Maximum CNAME chain depth followed by the resolver.
pub const MAX_CNAME_DEPTH: usize = 12;

/// Standard DoH MIME type (RFC 8484 §4.1).
pub const DOH_CONTENT_TYPE: &str = "application/dns-message";

/// Default minimum cache TTL in seconds.
pub const DEFAULT_MIN_TTL_SECS: u32 = 10;

/// Default maximum cache TTL in seconds (24 hours).
pub const DEFAULT_MAX_TTL_SECS: u32 = 86_400;

/// Default negative cache TTL when SOA is absent.
pub const DEFAULT_NEGATIVE_TTL_SECS: u32 = 60;

// ============================================================================
// Error Types
// ============================================================================

/// Errors produced by DNS wire encoding/decoding and DoH resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsError {
    /// Input buffer ended before the expected field completed.
    UnexpectedEof,
    /// DNS header or record had an invalid wire length.
    InvalidLength(String),
    /// Domain label exceeded 63 bytes or contained invalid structure.
    InvalidLabel(String),
    /// Domain name exceeded 255 bytes.
    NameTooLong,
    /// Compression pointer pointed out of bounds or formed a cycle.
    InvalidCompressionPointer(usize),
    /// Invalid or malformed RDATA for a specific record type.
    InvalidRdata(String),
    /// Invalid Base64URL encoding in DoH GET query.
    InvalidBase64Url(String),
    /// HTTP framing or status error during DoH exchange.
    HttpError { status: u16, message: String },
    /// Transport-level I/O or connectivity failure.
    TransportError(String),
    /// All configured DoH upstreams failed or are in circuit-breaker cooldown.
    AllUpstreamsFailed(Vec<String>),
    /// CNAME chain exceeded `MAX_CNAME_DEPTH` or formed a cycle.
    CnameLoop(String),
    /// DNS server returned a non-zero RCODE.
    DnsResponseError(DnsRcode),
}

impl fmt::Display for DnsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of DNS wire buffer"),
            Self::InvalidLength(msg) => write!(f, "invalid DNS length: {msg}"),
            Self::InvalidLabel(msg) => write!(f, "invalid DNS label: {msg}"),
            Self::NameTooLong => write!(f, "DNS domain name exceeds 255 bytes"),
            Self::InvalidCompressionPointer(off) => {
                write!(f, "invalid or cyclic DNS compression pointer at offset {off}")
            }
            Self::InvalidRdata(msg) => write!(f, "invalid DNS RDATA: {msg}"),
            Self::InvalidBase64Url(msg) => write!(f, "invalid base64url: {msg}"),
            Self::HttpError { status, message } => {
                write!(f, "DoH HTTP error {status}: {message}")
            }
            Self::TransportError(msg) => write!(f, "DoH transport error: {msg}"),
            Self::AllUpstreamsFailed(errs) => {
                write!(f, "all DoH upstreams failed: {}", errs.join("; "))
            }
            Self::CnameLoop(name) => write!(f, "CNAME loop or excessive depth at {name}"),
            Self::DnsResponseError(rc) => write!(f, "DNS response error: {rc:?}"),
        }
    }
}

impl std::error::Error for DnsError {}

// ============================================================================
// DNS Enums (Opcode, Rcode, Class, RecordType)
// ============================================================================

/// DNS header OPCODE (RFC 1035 §4.1.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DnsOpcode {
    Query,
    IQuery,
    Status,
    Notify,
    Update,
    Unknown(u8),
}

impl DnsOpcode {
    pub fn from_u8(v: u8) -> Self {
        match v & 0x0F {
            0 => Self::Query,
            1 => Self::IQuery,
            2 => Self::Status,
            4 => Self::Notify,
            5 => Self::Update,
            other => Self::Unknown(other),
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::Query => 0,
            Self::IQuery => 1,
            Self::Status => 2,
            Self::Notify => 4,
            Self::Update => 5,
            Self::Unknown(v) => v & 0x0F,
        }
    }
}

/// DNS response code RCODE (RFC 1035 §4.1.1 & RFC 6895).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DnsRcode {
    NoError,
    FormErr,
    ServFail,
    NxDomain,
    NotImp,
    Refused,
    YxDomain,
    YxRrSet,
    NxRrSet,
    NotAuth,
    NotZone,
    Unknown(u8),
}

impl DnsRcode {
    pub fn from_u8(v: u8) -> Self {
        match v & 0x0F {
            0 => Self::NoError,
            1 => Self::FormErr,
            2 => Self::ServFail,
            3 => Self::NxDomain,
            4 => Self::NotImp,
            5 => Self::Refused,
            6 => Self::YxDomain,
            7 => Self::YxRrSet,
            8 => Self::NxRrSet,
            9 => Self::NotAuth,
            10 => Self::NotZone,
            other => Self::Unknown(other),
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::NoError => 0,
            Self::FormErr => 1,
            Self::ServFail => 2,
            Self::NxDomain => 3,
            Self::NotImp => 4,
            Self::Refused => 5,
            Self::YxDomain => 6,
            Self::YxRrSet => 7,
            Self::NxRrSet => 8,
            Self::NotAuth => 9,
            Self::NotZone => 10,
            Self::Unknown(v) => v & 0x0F,
        }
    }
}

/// DNS CLASS (RFC 1035 §3.2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DnsClass {
    In,
    Cs,
    Ch,
    Hs,
    Any,
    Unknown(u16),
}

impl DnsClass {
    pub fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::In,
            2 => Self::Cs,
            3 => Self::Ch,
            4 => Self::Hs,
            255 => Self::Any,
            other => Self::Unknown(other),
        }
    }

    pub fn to_u16(self) -> u16 {
        match self {
            Self::In => 1,
            Self::Cs => 2,
            Self::Ch => 3,
            Self::Hs => 4,
            Self::Any => 255,
            Self::Unknown(v) => v,
        }
    }
}

/// DNS Resource Record TYPE (RFC 1035, RFC 3596, RFC 2782, RFC 6891, RFC 9460).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RecordType {
    A,
    Ns,
    Cname,
    Soa,
    Ptr,
    Mx,
    Txt,
    Aaaa,
    Srv,
    Opt,
    Svcb,
    Https,
    Caa,
    Any,
    Unknown(u16),
}

impl RecordType {
    pub fn from_u16(v: u16) -> Self {
        match v {
            1 => Self::A,
            2 => Self::Ns,
            5 => Self::Cname,
            6 => Self::Soa,
            12 => Self::Ptr,
            15 => Self::Mx,
            16 => Self::Txt,
            28 => Self::Aaaa,
            33 => Self::Srv,
            41 => Self::Opt,
            64 => Self::Svcb,
            65 => Self::Https,
            255 => Self::Any,
            257 => Self::Caa,
            other => Self::Unknown(other),
        }
    }

    pub fn to_u16(self) -> u16 {
        match self {
            Self::A => 1,
            Self::Ns => 2,
            Self::Cname => 5,
            Self::Soa => 6,
            Self::Ptr => 12,
            Self::Mx => 15,
            Self::Txt => 16,
            Self::Aaaa => 28,
            Self::Srv => 33,
            Self::Opt => 41,
            Self::Svcb => 64,
            Self::Https => 65,
            Self::Any => 255,
            Self::Caa => 257,
            Self::Unknown(v) => v,
        }
    }
}

// ============================================================================
// DNS Header (RFC 1035 §4.1.1)
// ============================================================================

/// 12-byte DNS message header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsHeader {
    pub id: u16,
    pub is_response: bool,
    pub opcode: DnsOpcode,
    pub authoritative: bool,
    pub truncated: bool,
    pub recursion_desired: bool,
    pub recursion_available: bool,
    pub authentic_data: bool,
    pub checking_disabled: bool,
    pub rcode: DnsRcode,
    pub qdcount: u16,
    pub ancount: u16,
    pub nscount: u16,
    pub arcount: u16,
}

impl Default for DnsHeader {
    fn default() -> Self {
        Self {
            id: 0,
            is_response: false,
            opcode: DnsOpcode::Query,
            authoritative: false,
            truncated: false,
            recursion_desired: true,
            recursion_available: false,
            authentic_data: false,
            checking_disabled: false,
            rcode: DnsRcode::NoError,
            qdcount: 0,
            ancount: 0,
            nscount: 0,
            arcount: 0,
        }
    }
}

impl DnsHeader {
    /// Encode the 12-byte DNS header into `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.id.to_be_bytes());
        let mut flags: u16 = 0;
        if self.is_response {
            flags |= 1 << 15;
        }
        flags |= u16::from(self.opcode.to_u8() & 0x0F) << 11;
        if self.authoritative {
            flags |= 1 << 10;
        }
        if self.truncated {
            flags |= 1 << 9;
        }
        if self.recursion_desired {
            flags |= 1 << 8;
        }
        if self.recursion_available {
            flags |= 1 << 7;
        }
        if self.authentic_data {
            flags |= 1 << 5;
        }
        if self.checking_disabled {
            flags |= 1 << 4;
        }
        flags |= u16::from(self.rcode.to_u8() & 0x0F);

        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(&self.qdcount.to_be_bytes());
        out.extend_from_slice(&self.ancount.to_be_bytes());
        out.extend_from_slice(&self.nscount.to_be_bytes());
        out.extend_from_slice(&self.arcount.to_be_bytes());
    }

    /// Decode a 12-byte DNS header from `buf`.
    pub fn decode(buf: &[u8]) -> Result<Self, DnsError> {
        if buf.len() < DNS_HEADER_LEN {
            return Err(DnsError::UnexpectedEof);
        }
        let id = u16::from_be_bytes([buf[0], buf[1]]);
        let flags = u16::from_be_bytes([buf[2], buf[3]]);
        let qdcount = u16::from_be_bytes([buf[4], buf[5]]);
        let ancount = u16::from_be_bytes([buf[6], buf[7]]);
        let nscount = u16::from_be_bytes([buf[8], buf[9]]);
        let arcount = u16::from_be_bytes([buf[10], buf[11]]);

        Ok(Self {
            id,
            is_response: (flags & (1 << 15)) != 0,
            opcode: DnsOpcode::from_u8(((flags >> 11) & 0x0F) as u8),
            authoritative: (flags & (1 << 10)) != 0,
            truncated: (flags & (1 << 9)) != 0,
            recursion_desired: (flags & (1 << 8)) != 0,
            recursion_available: (flags & (1 << 7)) != 0,
            authentic_data: (flags & (1 << 5)) != 0,
            checking_disabled: (flags & (1 << 4)) != 0,
            rcode: DnsRcode::from_u8((flags & 0x0F) as u8),
            qdcount,
            ancount,
            nscount,
            arcount,
        })
    }
}

// ============================================================================
// Domain Name Wire Codec (with RFC 1035 §4.1.4 Compression)
// ============================================================================

/// Normalize a domain name to lowercase without trailing dot (empty string for root).
pub fn normalize_domain(name: &str) -> String {
    let trimmed = name.trim().trim_end_matches('.');
    trimmed.to_ascii_lowercase()
}

/// Encode a DNS domain name without compression pointers.
pub fn encode_domain_name(name: &str, out: &mut Vec<u8>) -> Result<(), DnsError> {
    encode_domain_name_inner(name, out, None)
}

/// Encode a DNS domain name using an optional suffix compression table.
pub fn encode_domain_name_compressed(
    name: &str,
    out: &mut Vec<u8>,
    compression: &mut HashMap<String, u16>,
) -> Result<(), DnsError> {
    encode_domain_name_inner(name, out, Some(compression))
}

fn encode_domain_name_inner(
    name: &str,
    out: &mut Vec<u8>,
    mut compression: Option<&mut HashMap<String, u16>>,
) -> Result<(), DnsError> {
    let trimmed = name.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        out.push(0);
        return Ok(());
    }

    let labels: Vec<&str> = trimmed.split('.').collect();
    let mut total_wire_len: usize = 1; // trailing root null
    for label in &labels {
        if label.is_empty() {
            return Err(DnsError::InvalidLabel("empty label in domain name".into()));
        }
        if label.len() > MAX_LABEL_LEN {
            return Err(DnsError::InvalidLabel(format!(
                "label '{}' exceeds {} bytes",
                label, MAX_LABEL_LEN
            )));
        }
        total_wire_len += 1 + label.len();
    }
    if total_wire_len > MAX_NAME_LEN {
        return Err(DnsError::NameTooLong);
    }

    for i in 0..labels.len() {
        let suffix = labels[i..].join(".").to_ascii_lowercase();
        if let Some(table) = compression.as_deref_mut() {
            if let Some(&offset) = table.get(&suffix) {
                let ptr = 0xC000u16 | (offset & 0x3FFF);
                out.extend_from_slice(&ptr.to_be_bytes());
                return Ok(());
            }
            if out.len() <= 0x3FFF {
                table.insert(suffix, out.len() as u16);
            }
        }
        let label = labels[i].as_bytes();
        out.push(label.len() as u8);
        out.extend_from_slice(label);
    }

    out.push(0);
    Ok(())
}

/// Decode a DNS domain name starting at `offset` in the full packet `buf`.
/// Returns `(domain_name, next_offset_after_name_in_stream)`.
/// Handles RFC 1035 §4.1.4 compression pointers and guards against pointer loops.
pub fn decode_domain_name(buf: &[u8], start_offset: usize) -> Result<(String, usize), DnsError> {
    let mut labels: Vec<String> = Vec::new();
    let mut pos = start_offset;
    let mut end_offset = start_offset;
    let mut jumped = false;
    let mut jumps = 0usize;
    let mut total_wire_len = 0usize;
    let mut visited: Vec<usize> = Vec::new();

    loop {
        if pos >= buf.len() {
            return Err(DnsError::UnexpectedEof);
        }
        let len_byte = buf[pos];

        if len_byte == 0 {
            if !jumped {
                end_offset = pos + 1;
            }
            break;
        }

        // Compression pointer: top two bits are 11 (0xC0).
        if (len_byte & 0xC0) == 0xC0 {
            if pos + 1 >= buf.len() {
                return Err(DnsError::UnexpectedEof);
            }
            let ptr = (usize::from(len_byte & 0x3F) << 8) | usize::from(buf[pos + 1]);
            if ptr >= buf.len() {
                return Err(DnsError::InvalidCompressionPointer(ptr));
            }
            if visited.contains(&ptr) || jumps >= MAX_COMPRESSION_JUMPS {
                return Err(DnsError::InvalidCompressionPointer(ptr));
            }
            visited.push(ptr);
            if !jumped {
                end_offset = pos + 2;
                jumped = true;
            }
            pos = ptr;
            jumps += 1;
            continue;
        }

        // Reserved label types (01 or 10) are invalid in standard RFC 1035 names.
        if (len_byte & 0xC0) != 0 {
            return Err(DnsError::InvalidLabel(format!(
                "unsupported label type bits 0x{:02X}",
                len_byte & 0xC0
            )));
        }

        let label_len = usize::from(len_byte);
        if label_len > MAX_LABEL_LEN {
            return Err(DnsError::InvalidLabel(format!(
                "label length {label_len} exceeds {MAX_LABEL_LEN}"
            )));
        }
        total_wire_len += 1 + label_len;
        if total_wire_len >= MAX_NAME_LEN {
            return Err(DnsError::NameTooLong);
        }
        if pos + 1 + label_len > buf.len() {
            return Err(DnsError::UnexpectedEof);
        }

        let label_bytes = &buf[pos + 1..pos + 1 + label_len];
        let label_str = String::from_utf8_lossy(label_bytes).to_ascii_lowercase();
        labels.push(label_str);
        pos += 1 + label_len;
        if !jumped {
            end_offset = pos;
        }
    }

    Ok((labels.join("."), end_offset))
}

// ============================================================================
// RFC 9460 SVCB / HTTPS SvcParam & Record
// ============================================================================

/// Known SvcParamKey numeric identifiers (RFC 9460 §14.3.2).
pub mod svc_param_key {
    pub const MANDATORY: u16 = 0;
    pub const ALPN: u16 = 1;
    pub const NO_DEFAULT_ALPN: u16 = 2;
    pub const PORT: u16 = 3;
    pub const IPV4_HINT: u16 = 4;
    pub const ECH: u16 = 5;
    pub const IPV6_HINT: u16 = 6;
    pub const DOH_PATH: u16 = 7;
}

/// A single RFC 9460 SVCB / HTTPS service parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvcParam {
    /// Key 0: list of mandatory SvcParamKeys.
    Mandatory(Vec<u16>),
    /// Key 1: supported ALPN protocol IDs (e.g., `"h3"`, `"h2"`, `"http/1.1"`).
    Alpn(Vec<String>),
    /// Key 2: server does not support the default ALPN for the scheme.
    NoDefaultAlpn,
    /// Key 3: alternative port number.
    Port(u16),
    /// Key 4: IPv4 address hints.
    Ipv4Hint(Vec<Ipv4Addr>),
    /// Key 5: Encrypted Client Hello (ECH) config list bytes.
    Ech(Vec<u8>),
    /// Key 6: IPv6 address hints.
    Ipv6Hint(Vec<Ipv6Addr>),
    /// Key 7: DoH URI template path (RFC 9461).
    DohPath(String),
    /// Any other / experimental SvcParamKey.
    Unknown { key: u16, value: Vec<u8> },
}

impl SvcParam {
    /// Numeric SvcParamKey for wire ordering (RFC 9460 §2.2 requires ascending key order).
    pub fn key_id(&self) -> u16 {
        match self {
            Self::Mandatory(_) => svc_param_key::MANDATORY,
            Self::Alpn(_) => svc_param_key::ALPN,
            Self::NoDefaultAlpn => svc_param_key::NO_DEFAULT_ALPN,
            Self::Port(_) => svc_param_key::PORT,
            Self::Ipv4Hint(_) => svc_param_key::IPV4_HINT,
            Self::Ech(_) => svc_param_key::ECH,
            Self::Ipv6Hint(_) => svc_param_key::IPV6_HINT,
            Self::DohPath(_) => svc_param_key::DOH_PATH,
            Self::Unknown { key, .. } => *key,
        }
    }

    /// Encode this SvcParam (key u16 + value_len u16 + value bytes) into `out`.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), DnsError> {
        let mut val = Vec::new();
        match self {
            Self::Mandatory(keys) => {
                for &k in keys {
                    val.extend_from_slice(&k.to_be_bytes());
                }
            }
            Self::Alpn(protos) => {
                for p in protos {
                    let b = p.as_bytes();
                    if b.is_empty() || b.len() > 255 {
                        return Err(DnsError::InvalidRdata(format!(
                            "invalid ALPN protocol length: {}",
                            b.len()
                        )));
                    }
                    val.push(b.len() as u8);
                    val.extend_from_slice(b);
                }
            }
            Self::NoDefaultAlpn => {}
            Self::Port(port) => {
                val.extend_from_slice(&port.to_be_bytes());
            }
            Self::Ipv4Hint(addrs) => {
                for ip in addrs {
                    val.extend_from_slice(&ip.octets());
                }
            }
            Self::Ech(bytes) => {
                val.extend_from_slice(bytes);
            }
            Self::Ipv6Hint(addrs) => {
                for ip in addrs {
                    val.extend_from_slice(&ip.octets());
                }
            }
            Self::DohPath(template) => {
                val.extend_from_slice(template.as_bytes());
            }
            Self::Unknown { value, .. } => {
                val.extend_from_slice(value);
            }
        }

        if val.len() > u16::MAX as usize {
            return Err(DnsError::InvalidRdata("SvcParam value exceeds 65535 bytes".into()));
        }
        out.extend_from_slice(&self.key_id().to_be_bytes());
        out.extend_from_slice(&(val.len() as u16).to_be_bytes());
        out.extend_from_slice(&val);
        Ok(())
    }

    /// Decode a single SvcParam from `(key, value_bytes)`.
    pub fn decode(key: u16, val: &[u8]) -> Result<Self, DnsError> {
        match key {
            svc_param_key::MANDATORY => {
                if val.is_empty() || val.len() % 2 != 0 {
                    return Err(DnsError::InvalidRdata(
                        "SVCB mandatory param must be non-empty even byte count".into(),
                    ));
                }
                let mut keys = Vec::with_capacity(val.len() / 2);
                for chunk in val.chunks_exact(2) {
                    keys.push(u16::from_be_bytes([chunk[0], chunk[1]]));
                }
                Ok(Self::Mandatory(keys))
            }
            svc_param_key::ALPN => {
                let mut protos = Vec::new();
                let mut i = 0;
                while i < val.len() {
                    let plen = usize::from(val[i]);
                    i += 1;
                    if plen == 0 || i + plen > val.len() {
                        return Err(DnsError::InvalidRdata("malformed SVCB ALPN list".into()));
                    }
                    let s = String::from_utf8(val[i..i + plen].to_vec())
                        .map_err(|_| DnsError::InvalidRdata("non-UTF8 ALPN identifier".into()))?;
                    protos.push(s);
                    i += plen;
                }
                if protos.is_empty() {
                    return Err(DnsError::InvalidRdata("empty SVCB ALPN param".into()));
                }
                Ok(Self::Alpn(protos))
            }
            svc_param_key::NO_DEFAULT_ALPN => {
                if !val.is_empty() {
                    return Err(DnsError::InvalidRdata(
                        "no-default-alpn must have zero-length value".into(),
                    ));
                }
                Ok(Self::NoDefaultAlpn)
            }
            svc_param_key::PORT => {
                if val.len() != 2 {
                    return Err(DnsError::InvalidRdata("SVCB port must be 2 bytes".into()));
                }
                Ok(Self::Port(u16::from_be_bytes([val[0], val[1]])))
            }
            svc_param_key::IPV4_HINT => {
                if val.is_empty() || val.len() % 4 != 0 {
                    return Err(DnsError::InvalidRdata(
                        "SVCB ipv4hint must be non-empty multiple of 4 bytes".into(),
                    ));
                }
                let mut addrs = Vec::with_capacity(val.len() / 4);
                for c in val.chunks_exact(4) {
                    addrs.push(Ipv4Addr::new(c[0], c[1], c[2], c[3]));
                }
                Ok(Self::Ipv4Hint(addrs))
            }
            svc_param_key::ECH => Ok(Self::Ech(val.to_vec())),
            svc_param_key::IPV6_HINT => {
                if val.is_empty() || val.len() % 16 != 0 {
                    return Err(DnsError::InvalidRdata(
                        "SVCB ipv6hint must be non-empty multiple of 16 bytes".into(),
                    ));
                }
                let mut addrs = Vec::with_capacity(val.len() / 16);
                for c in val.chunks_exact(16) {
                    let mut arr = [0u8; 16];
                    arr.copy_from_slice(c);
                    addrs.push(Ipv6Addr::from(arr));
                }
                Ok(Self::Ipv6Hint(addrs))
            }
            svc_param_key::DOH_PATH => {
                let s = String::from_utf8(val.to_vec())
                    .map_err(|_| DnsError::InvalidRdata("invalid UTF-8 in dohpath".into()))?;
                Ok(Self::DohPath(s))
            }
            other => Ok(Self::Unknown {
                key: other,
                value: val.to_vec(),
            }),
        }
    }
}

/// RFC 9460 SVCB / HTTPS resource record RDATA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvcbRecord {
    /// 0 = AliasMode, >= 1 = ServiceMode (lower is higher priority).
    pub priority: u16,
    /// Target domain name (empty string represents `.` root / self-target in ServiceMode).
    pub target_name: String,
    /// Ordered list of SvcParams (must be empty in AliasMode).
    pub params: Vec<SvcParam>,
}

impl SvcbRecord {
    /// True if this record is in AliasMode (`priority == 0`).
    pub fn is_alias_mode(&self) -> bool {
        self.priority == 0
    }

    /// Return advertised ALPN protocols, if present.
    pub fn alpn_protocols(&self) -> &[String] {
        for p in &self.params {
            if let SvcParam::Alpn(list) = p {
                return list;
            }
        }
        &[]
    }

    /// True if this HTTPS/SVCB record advertises HTTP/3 (`h3` or `h3-*`).
    pub fn supports_h3(&self) -> bool {
        self.alpn_protocols()
            .iter()
            .any(|p| p == "h3" || p.starts_with("h3-"))
    }

    /// True if this HTTPS/SVCB record advertises HTTP/2 (`h2`).
    pub fn supports_h2(&self) -> bool {
        self.alpn_protocols().iter().any(|p| p == "h2")
    }

    /// Return IPv4 hints, if present.
    pub fn ipv4_hints(&self) -> &[Ipv4Addr] {
        for p in &self.params {
            if let SvcParam::Ipv4Hint(list) = p {
                return list;
            }
        }
        &[]
    }

    /// Return IPv6 hints, if present.
    pub fn ipv6_hints(&self) -> &[Ipv6Addr] {
        for p in &self.params {
            if let SvcParam::Ipv6Hint(list) = p {
                return list;
            }
        }
        &[]
    }

    /// Return custom port, if advertised.
    pub fn port(&self) -> Option<u16> {
        for p in &self.params {
            if let SvcParam::Port(port) = p {
                return Some(*port);
            }
        }
        None
    }

    /// Return Encrypted Client Hello (ECH) config bytes, if present.
    pub fn ech_config(&self) -> Option<&[u8]> {
        for p in &self.params {
            if let SvcParam::Ech(bytes) = p {
                return Some(bytes);
            }
        }
        None
    }

    /// Encode SVCB/HTTPS RDATA in wire format (RFC 9460 §2.2).
    /// Note: TargetName in SVCB/HTTPS RDATA MUST NOT be compressed (RFC 9460 §2.2).
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), DnsError> {
        out.extend_from_slice(&self.priority.to_be_bytes());
        encode_domain_name(&self.target_name, out)?;
        if self.priority > 0 {
            let mut sorted = self.params.clone();
            sorted.sort_by_key(|p| p.key_id());
            for p in &sorted {
                p.encode(out)?;
            }
        }
        Ok(())
    }

    /// Decode SVCB/HTTPS RDATA from `rdata` slice.
    pub fn decode(rdata: &[u8]) -> Result<Self, DnsError> {
        if rdata.len() < 3 {
            return Err(DnsError::InvalidRdata("SVCB/HTTPS RDATA too short".into()));
        }
        let priority = u16::from_be_bytes([rdata[0], rdata[1]]);
        // RFC 9460 §2.2: TargetName in SVCB/HTTPS is uncompressed, so decoding against `rdata` directly is exact.
        let (target_name, mut pos) = decode_domain_name(rdata, 2)?;
        let mut params = Vec::new();
        let mut last_key: Option<u16> = None;

        while pos < rdata.len() {
            if pos + 4 > rdata.len() {
                return Err(DnsError::InvalidRdata(
                    "truncated SvcParam header in SVCB/HTTPS".into(),
                ));
            }
            let key = u16::from_be_bytes([rdata[pos], rdata[pos + 1]]);
            let val_len = usize::from(u16::from_be_bytes([rdata[pos + 2], rdata[pos + 3]]));
            pos += 4;
            if pos + val_len > rdata.len() {
                return Err(DnsError::InvalidRdata(
                    "truncated SvcParam value in SVCB/HTTPS".into(),
                ));
            }
            if let Some(prev) = last_key {
                if key <= prev {
                    return Err(DnsError::InvalidRdata(format!(
                        "SvcParam keys not strictly increasing: {prev} then {key}"
                    )));
                }
            }
            last_key = Some(key);
            let param = SvcParam::decode(key, &rdata[pos..pos + val_len])?;
            params.push(param);
            pos += val_len;
        }

        Ok(Self {
            priority,
            target_name,
            params,
        })
    }
}

// ============================================================================
// EDNS0 OPT & Structured RDATA
// ============================================================================

/// EDNS0 OPT pseudo-record data (RFC 6891).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edns0Opt {
    pub udp_payload_size: u16,
    pub extended_rcode: u8,
    pub version: u8,
    pub dnssec_ok: bool,
    pub options: Vec<(u16, Vec<u8>)>,
}

impl Default for Edns0Opt {
    fn default() -> Self {
        Self {
            udp_payload_size: 1232,
            extended_rcode: 0,
            version: 0,
            dnssec_ok: false,
            options: Vec::new(),
        }
    }
}

/// SOA record fields (RFC 1035 §3.3.13), used for negative caching (RFC 2308).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoaRecord {
    pub mname: String,
    pub rname: String,
    pub serial: u32,
    pub refresh: u32,
    pub retry: u32,
    pub expire: u32,
    pub minimum: u32,
}

/// Structured DNS Resource Record Data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsRdata {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Cname(String),
    Ns(String),
    Ptr(String),
    Mx {
        preference: u16,
        exchange: String,
    },
    Txt(Vec<Vec<u8>>),
    Srv {
        priority: u16,
        weight: u16,
        port: u16,
        target: String,
    },
    Soa(SoaRecord),
    Svcb(SvcbRecord),
    Https(SvcbRecord),
    Caa {
        flags: u8,
        tag: String,
        value: Vec<u8>,
    },
    Opt(Edns0Opt),
    Unknown {
        rtype: u16,
        data: Vec<u8>,
    },
}

impl DnsRdata {
    /// Return the corresponding `RecordType`.
    pub fn record_type(&self) -> RecordType {
        match self {
            Self::A(_) => RecordType::A,
            Self::Aaaa(_) => RecordType::Aaaa,
            Self::Cname(_) => RecordType::Cname,
            Self::Ns(_) => RecordType::Ns,
            Self::Ptr(_) => RecordType::Ptr,
            Self::Mx { .. } => RecordType::Mx,
            Self::Txt(_) => RecordType::Txt,
            Self::Srv { .. } => RecordType::Srv,
            Self::Soa(_) => RecordType::Soa,
            Self::Svcb(_) => RecordType::Svcb,
            Self::Https(_) => RecordType::Https,
            Self::Caa { .. } => RecordType::Caa,
            Self::Opt(_) => RecordType::Opt,
            Self::Unknown { rtype, .. } => RecordType::from_u16(*rtype),
        }
    }

    /// For `Txt` records, return each character-string decoded as UTF-8 (lossy).
    pub fn txt_strings(&self) -> Option<Vec<String>> {
        match self {
            Self::Txt(chunks) => Some(
                chunks
                    .iter()
                    .map(|c| String::from_utf8_lossy(c).into_owned())
                    .collect(),
            ),
            _ => None,
        }
    }

    /// Encode RDATA bytes into `out`.
    pub fn encode(
        &self,
        out: &mut Vec<u8>,
        mut compression: Option<&mut HashMap<String, u16>>,
    ) -> Result<(), DnsError> {
        match self {
            Self::A(ip) => out.extend_from_slice(&ip.octets()),
            Self::Aaaa(ip) => out.extend_from_slice(&ip.octets()),
            Self::Cname(name) | Self::Ns(name) | Self::Ptr(name) => {
                encode_domain_name_inner(name, out, compression)?;
            }
            Self::Mx {
                preference,
                exchange,
            } => {
                out.extend_from_slice(&preference.to_be_bytes());
                encode_domain_name_inner(exchange, out, compression)?;
            }
            Self::Txt(chunks) => {
                for c in chunks {
                    if c.len() > 255 {
                        return Err(DnsError::InvalidRdata(
                            "TXT character-string exceeds 255 bytes".into(),
                        ));
                    }
                    out.push(c.len() as u8);
                    out.extend_from_slice(c);
                }
            }
            Self::Srv {
                priority,
                weight,
                port,
                target,
            } => {
                out.extend_from_slice(&priority.to_be_bytes());
                out.extend_from_slice(&weight.to_be_bytes());
                out.extend_from_slice(&port.to_be_bytes());
                // RFC 2782: SRV target SHOULD NOT be compressed.
                encode_domain_name(target, out)?;
            }
            Self::Soa(soa) => {
                encode_domain_name_inner(&soa.mname, out, compression.as_deref_mut())?;
                encode_domain_name_inner(&soa.rname, out, compression)?;
                out.extend_from_slice(&soa.serial.to_be_bytes());
                out.extend_from_slice(&soa.refresh.to_be_bytes());
                out.extend_from_slice(&soa.retry.to_be_bytes());
                out.extend_from_slice(&soa.expire.to_be_bytes());
                out.extend_from_slice(&soa.minimum.to_be_bytes());
            }
            Self::Svcb(rec) | Self::Https(rec) => {
                rec.encode(out)?;
            }
            Self::Caa { flags, tag, value } => {
                let tag_bytes = tag.as_bytes();
                if tag_bytes.is_empty() || tag_bytes.len() > 255 {
                    return Err(DnsError::InvalidRdata("invalid CAA tag length".into()));
                }
                out.push(*flags);
                out.push(tag_bytes.len() as u8);
                out.extend_from_slice(tag_bytes);
                out.extend_from_slice(value);
            }
            Self::Opt(opt) => {
                for (code, data) in &opt.options {
                    if data.len() > u16::MAX as usize {
                        return Err(DnsError::InvalidRdata("EDNS0 option too large".into()));
                    }
                    out.extend_from_slice(&code.to_be_bytes());
                    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
                    out.extend_from_slice(data);
                }
            }
            Self::Unknown { data, .. } => {
                out.extend_from_slice(data);
            }
        }
        Ok(())
    }

    /// Decode RDATA of type `rtype` from `full_packet[rdata_offset..rdata_offset + rdlength]`.
    pub fn decode(
        rtype: RecordType,
        full_packet: &[u8],
        rdata_offset: usize,
        rdlength: usize,
        raw_class: u16,
        raw_ttl: u32,
    ) -> Result<Self, DnsError> {
        if rdata_offset + rdlength > full_packet.len() {
            return Err(DnsError::UnexpectedEof);
        }
        let slice = &full_packet[rdata_offset..rdata_offset + rdlength];
        match rtype {
            RecordType::A => {
                if slice.len() != 4 {
                    return Err(DnsError::InvalidRdata(format!(
                        "A record must be 4 bytes, got {}",
                        slice.len()
                    )));
                }
                Ok(Self::A(Ipv4Addr::new(
                    slice[0], slice[1], slice[2], slice[3],
                )))
            }
            RecordType::Aaaa => {
                if slice.len() != 16 {
                    return Err(DnsError::InvalidRdata(format!(
                        "AAAA record must be 16 bytes, got {}",
                        slice.len()
                    )));
                }
                let mut octets = [0u8; 16];
                octets.copy_from_slice(slice);
                Ok(Self::Aaaa(Ipv6Addr::from(octets)))
            }
            RecordType::Cname => {
                let (name, _) = decode_domain_name(full_packet, rdata_offset)?;
                Ok(Self::Cname(name))
            }
            RecordType::Ns => {
                let (name, _) = decode_domain_name(full_packet, rdata_offset)?;
                Ok(Self::Ns(name))
            }
            RecordType::Ptr => {
                let (name, _) = decode_domain_name(full_packet, rdata_offset)?;
                Ok(Self::Ptr(name))
            }
            RecordType::Mx => {
                if slice.len() < 3 {
                    return Err(DnsError::InvalidRdata("MX record too short".into()));
                }
                let preference = u16::from_be_bytes([slice[0], slice[1]]);
                let (exchange, _) = decode_domain_name(full_packet, rdata_offset + 2)?;
                Ok(Self::Mx {
                    preference,
                    exchange,
                })
            }
            RecordType::Txt => {
                let mut chunks = Vec::new();
                let mut pos = 0;
                while pos < slice.len() {
                    let clen = usize::from(slice[pos]);
                    pos += 1;
                    if pos + clen > slice.len() {
                        return Err(DnsError::InvalidRdata("truncated TXT chunk".into()));
                    }
                    chunks.push(slice[pos..pos + clen].to_vec());
                    pos += clen;
                }
                Ok(Self::Txt(chunks))
            }
            RecordType::Srv => {
                if slice.len() < 7 {
                    return Err(DnsError::InvalidRdata("SRV record too short".into()));
                }
                let priority = u16::from_be_bytes([slice[0], slice[1]]);
                let weight = u16::from_be_bytes([slice[2], slice[3]]);
                let port = u16::from_be_bytes([slice[4], slice[5]]);
                let (target, _) = decode_domain_name(full_packet, rdata_offset + 6)?;
                Ok(Self::Srv {
                    priority,
                    weight,
                    port,
                    target,
                })
            }
            RecordType::Soa => {
                let (mname, next) = decode_domain_name(full_packet, rdata_offset)?;
                let (rname, next2) = decode_domain_name(full_packet, next)?;
                if next2 + 20 > rdata_offset + rdlength {
                    return Err(DnsError::InvalidRdata("SOA numeric fields truncated".into()));
                }
                let s = &full_packet[next2..next2 + 20];
                Ok(Self::Soa(SoaRecord {
                    mname,
                    rname,
                    serial: u32::from_be_bytes([s[0], s[1], s[2], s[3]]),
                    refresh: u32::from_be_bytes([s[4], s[5], s[6], s[7]]),
                    retry: u32::from_be_bytes([s[8], s[9], s[10], s[11]]),
                    expire: u32::from_be_bytes([s[12], s[13], s[14], s[15]]),
                    minimum: u32::from_be_bytes([s[16], s[17], s[18], s[19]]),
                }))
            }
            RecordType::Svcb => Ok(Self::Svcb(SvcbRecord::decode(slice)?)),
            RecordType::Https => Ok(Self::Https(SvcbRecord::decode(slice)?)),
            RecordType::Caa => {
                if slice.len() < 2 {
                    return Err(DnsError::InvalidRdata("CAA record too short".into()));
                }
                let flags = slice[0];
                let tag_len = usize::from(slice[1]);
                if 2 + tag_len > slice.len() {
                    return Err(DnsError::InvalidRdata("CAA tag truncated".into()));
                }
                let tag = String::from_utf8_lossy(&slice[2..2 + tag_len]).into_owned();
                let value = slice[2 + tag_len..].to_vec();
                Ok(Self::Caa { flags, tag, value })
            }
            RecordType::Opt => {
                let extended_rcode = ((raw_ttl >> 24) & 0xFF) as u8;
                let version = ((raw_ttl >> 16) & 0xFF) as u8;
                let dnssec_ok = (raw_ttl & 0x8000) != 0;
                let mut options = Vec::new();
                let mut pos = 0;
                while pos < slice.len() {
                    if pos + 4 > slice.len() {
                        return Err(DnsError::InvalidRdata("truncated EDNS0 option".into()));
                    }
                    let code = u16::from_be_bytes([slice[pos], slice[pos + 1]]);
                    let olen = usize::from(u16::from_be_bytes([slice[pos + 2], slice[pos + 3]]));
                    pos += 4;
                    if pos + olen > slice.len() {
                        return Err(DnsError::InvalidRdata("truncated EDNS0 option data".into()));
                    }
                    options.push((code, slice[pos..pos + olen].to_vec()));
                    pos += olen;
                }
                Ok(Self::Opt(Edns0Opt {
                    udp_payload_size: raw_class,
                    extended_rcode,
                    version,
                    dnssec_ok,
                    options,
                }))
            }
            other => Ok(Self::Unknown {
                rtype: other.to_u16(),
                data: slice.to_vec(),
            }),
        }
    }
}

// ============================================================================
// Question, Resource Record, and Full DNS Message
// ============================================================================

/// DNS Question section entry (RFC 1035 §4.1.2).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DnsQuestion {
    pub qname: String,
    pub qtype: RecordType,
    pub qclass: DnsClass,
}

impl DnsQuestion {
    pub fn new(qname: impl Into<String>, qtype: RecordType) -> Self {
        Self {
            qname: normalize_domain(&qname.into()),
            qtype,
            qclass: DnsClass::In,
        }
    }

    pub fn encode(
        &self,
        out: &mut Vec<u8>,
        compression: Option<&mut HashMap<String, u16>>,
    ) -> Result<(), DnsError> {
        encode_domain_name_inner(&self.qname, out, compression)?;
        out.extend_from_slice(&self.qtype.to_u16().to_be_bytes());
        out.extend_from_slice(&self.qclass.to_u16().to_be_bytes());
        Ok(())
    }

    pub fn decode(buf: &[u8], offset: usize) -> Result<(Self, usize), DnsError> {
        let (qname, pos) = decode_domain_name(buf, offset)?;
        if pos + 4 > buf.len() {
            return Err(DnsError::UnexpectedEof);
        }
        let qtype = RecordType::from_u16(u16::from_be_bytes([buf[pos], buf[pos + 1]]));
        let qclass = DnsClass::from_u16(u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]));
        Ok((
            Self {
                qname,
                qtype,
                qclass,
            },
            pos + 4,
        ))
    }
}

/// DNS Resource Record (RFC 1035 §4.1.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsResourceRecord {
    pub name: String,
    pub rtype: RecordType,
    pub rclass: DnsClass,
    pub ttl: u32,
    pub rdata: DnsRdata,
}

impl DnsResourceRecord {
    pub fn new(name: impl Into<String>, ttl: u32, rdata: DnsRdata) -> Self {
        let rtype = rdata.record_type();
        Self {
            name: normalize_domain(&name.into()),
            rtype,
            rclass: DnsClass::In,
            ttl,
            rdata,
        }
    }

    pub fn encode(
        &self,
        out: &mut Vec<u8>,
        mut compression: Option<&mut HashMap<String, u16>>,
    ) -> Result<(), DnsError> {
        encode_domain_name_inner(&self.name, out, compression.as_deref_mut())?;
        out.extend_from_slice(&self.rtype.to_u16().to_be_bytes());

        if let DnsRdata::Opt(opt) = &self.rdata {
            out.extend_from_slice(&opt.udp_payload_size.to_be_bytes());
            let mut ttl_flags = (u32::from(opt.extended_rcode) << 24)
                | (u32::from(opt.version) << 16);
            if opt.dnssec_ok {
                ttl_flags |= 0x8000;
            }
            out.extend_from_slice(&ttl_flags.to_be_bytes());
        } else {
            out.extend_from_slice(&self.rclass.to_u16().to_be_bytes());
            out.extend_from_slice(&self.ttl.to_be_bytes());
        }

        // Reserve 2 bytes for RDLENGTH, encode RDATA directly into `out` so compression
        // offsets inside RDATA (e.g. CNAME/MX/SOA) remain exact!
        let rdlen_pos = out.len();
        out.extend_from_slice(&[0u8, 0u8]);
        let rdata_start = out.len();
        self.rdata.encode(out, compression)?;
        let rdlen = out.len() - rdata_start;
        if rdlen > u16::MAX as usize {
            return Err(DnsError::InvalidLength(format!(
                "RDATA length {rdlen} exceeds 65535"
            )));
        }
        let rdlen_bytes = (rdlen as u16).to_be_bytes();
        out[rdlen_pos] = rdlen_bytes[0];
        out[rdlen_pos + 1] = rdlen_bytes[1];
        Ok(())
    }

    pub fn decode(buf: &[u8], offset: usize) -> Result<(Self, usize), DnsError> {
        let (name, pos) = decode_domain_name(buf, offset)?;
        if pos + 10 > buf.len() {
            return Err(DnsError::UnexpectedEof);
        }
        let rtype = RecordType::from_u16(u16::from_be_bytes([buf[pos], buf[pos + 1]]));
        let raw_class = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]);
        let raw_ttl = u32::from_be_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]);
        let rdlength = usize::from(u16::from_be_bytes([buf[pos + 8], buf[pos + 9]]));
        let rdata_offset = pos + 10;

        let rdata = DnsRdata::decode(rtype, buf, rdata_offset, rdlength, raw_class, raw_ttl)?;
        Ok((
            Self {
                name,
                rtype,
                rclass: DnsClass::from_u16(raw_class),
                ttl: raw_ttl,
                rdata,
            },
            rdata_offset + rdlength,
        ))
    }
}

/// Complete DNS Message (Header + Questions + Answers + Authorities + Additionals).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsMessage {
    pub header: DnsHeader,
    pub questions: Vec<DnsQuestion>,
    pub answers: Vec<DnsResourceRecord>,
    pub authorities: Vec<DnsResourceRecord>,
    pub additionals: Vec<DnsResourceRecord>,
}

impl DnsMessage {
    /// Construct a standard recursive DNS query.
    /// RFC 8484 §4.1 recommends ID = 0 for DoH queries to maximize HTTP caching.
    pub fn new_query(id: u16, qname: impl Into<String>, qtype: RecordType) -> Self {
        Self {
            header: DnsHeader {
                id,
                recursion_desired: true,
                qdcount: 1,
                ..DnsHeader::default()
            },
            questions: vec![DnsQuestion::new(qname, qtype)],
            answers: Vec::new(),
            authorities: Vec::new(),
            additionals: Vec::new(),
        }
    }

    /// Construct a DoH-friendly query (ID = 0) with an EDNS0 OPT record.
    pub fn new_doh_query(qname: impl Into<String>, qtype: RecordType, dnssec_ok: bool) -> Self {
        let mut msg = Self::new_query(0, qname, qtype);
        msg.additionals.push(DnsResourceRecord {
            name: String::new(),
            rtype: RecordType::Opt,
            rclass: DnsClass::Unknown(1232),
            ttl: 0,
            rdata: DnsRdata::Opt(Edns0Opt {
                udp_payload_size: 1232,
                dnssec_ok,
                ..Edns0Opt::default()
            }),
        });
        msg.header.arcount = 1;
        msg
    }

    /// Construct a response skeleton matching a query.
    pub fn new_response(query: &DnsMessage, rcode: DnsRcode) -> Self {
        Self {
            header: DnsHeader {
                id: query.header.id,
                is_response: true,
                opcode: query.header.opcode,
                recursion_desired: query.header.recursion_desired,
                recursion_available: true,
                rcode,
                qdcount: query.questions.len() as u16,
                ..DnsHeader::default()
            },
            questions: query.questions.clone(),
            answers: Vec::new(),
            authorities: Vec::new(),
            additionals: Vec::new(),
        }
    }

    /// Encode this DNS message into wire format (without compression).
    pub fn encode(&self) -> Result<Vec<u8>, DnsError> {
        self.encode_with_compression(false)
    }

    /// Encode this DNS message into wire format with RFC 1035 §4.1.4 name compression.
    pub fn encode_compressed(&self) -> Result<Vec<u8>, DnsError> {
        self.encode_with_compression(true)
    }

    fn encode_with_compression(&self, compress: bool) -> Result<Vec<u8>, DnsError> {
        let mut header = self.header.clone();
        header.qdcount = u16::try_from(self.questions.len())
            .map_err(|_| DnsError::InvalidLength("too many questions".into()))?;
        header.ancount = u16::try_from(self.answers.len())
            .map_err(|_| DnsError::InvalidLength("too many answers".into()))?;
        header.nscount = u16::try_from(self.authorities.len())
            .map_err(|_| DnsError::InvalidLength("too many authorities".into()))?;
        header.arcount = u16::try_from(self.additionals.len())
            .map_err(|_| DnsError::InvalidLength("too many additionals".into()))?;

        let mut out = Vec::with_capacity(64);
        header.encode(&mut out);

        let mut table = HashMap::new();
        for q in &self.questions {
            q.encode(&mut out, if compress { Some(&mut table) } else { None })?;
        }
        for rr in &self.answers {
            rr.encode(&mut out, if compress { Some(&mut table) } else { None })?;
        }
        for rr in &self.authorities {
            rr.encode(&mut out, if compress { Some(&mut table) } else { None })?;
        }
        for rr in &self.additionals {
            rr.encode(&mut out, if compress { Some(&mut table) } else { None })?;
        }
        Ok(out)
    }

    /// Decode a complete DNS message from wire bytes.
    pub fn decode(buf: &[u8]) -> Result<Self, DnsError> {
        let header = DnsHeader::decode(buf)?;
        let mut pos = DNS_HEADER_LEN;

        let mut questions = Vec::with_capacity(usize::from(header.qdcount));
        for _ in 0..header.qdcount {
            let (q, next) = DnsQuestion::decode(buf, pos)?;
            questions.push(q);
            pos = next;
        }

        let mut answers = Vec::with_capacity(usize::from(header.ancount));
        for _ in 0..header.ancount {
            let (rr, next) = DnsResourceRecord::decode(buf, pos)?;
            answers.push(rr);
            pos = next;
        }

        let mut authorities = Vec::with_capacity(usize::from(header.nscount));
        for _ in 0..header.nscount {
            let (rr, next) = DnsResourceRecord::decode(buf, pos)?;
            authorities.push(rr);
            pos = next;
        }

        let mut additionals = Vec::with_capacity(usize::from(header.arcount));
        for _ in 0..header.arcount {
            let (rr, next) = DnsResourceRecord::decode(buf, pos)?;
            additionals.push(rr);
            pos = next;
        }

        Ok(Self {
            header,
            questions,
            answers,
            authorities,
            additionals,
        })
    }

    /// Extract all IPv4 addresses from the Answer section.
    pub fn a_records(&self) -> Vec<Ipv4Addr> {
        self.answers
            .iter()
            .filter_map(|rr| match rr.rdata {
                DnsRdata::A(ip) => Some(ip),
                _ => None,
            })
            .collect()
    }

    /// Extract all IPv6 addresses from the Answer section.
    pub fn aaaa_records(&self) -> Vec<Ipv6Addr> {
        self.answers
            .iter()
            .filter_map(|rr| match rr.rdata {
                DnsRdata::Aaaa(ip) => Some(ip),
                _ => None,
            })
            .collect()
    }

    /// Extract all CNAME targets from the Answer section in order.
    pub fn cname_records(&self) -> Vec<&str> {
        self.answers
            .iter()
            .filter_map(|rr| match &rr.rdata {
                DnsRdata::Cname(target) => Some(target.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Extract all TXT record strings from the Answer section.
    pub fn txt_records(&self) -> Vec<String> {
        self.answers
            .iter()
            .filter_map(|rr| rr.rdata.txt_strings())
            .flatten()
            .collect()
    }

    /// Extract all MX records `(preference, exchange)` sorted by preference ascending.
    pub fn mx_records(&self) -> Vec<(u16, &str)> {
        let mut mx: Vec<(u16, &str)> = self
            .answers
            .iter()
            .filter_map(|rr| match &rr.rdata {
                DnsRdata::Mx {
                    preference,
                    exchange,
                } => Some((*preference, exchange.as_str())),
                _ => None,
            })
            .collect();
        mx.sort_by_key(|&(pref, _)| pref);
        mx
    }

    /// Extract all SRV records `(priority, weight, port, target)` sorted by priority ascending.
    pub fn srv_records(&self) -> Vec<(u16, u16, u16, &str)> {
        let mut srv: Vec<(u16, u16, u16, &str)> = self
            .answers
            .iter()
            .filter_map(|rr| match &rr.rdata {
                DnsRdata::Srv {
                    priority,
                    weight,
                    port,
                    target,
                } => Some((*priority, *weight, *port, target.as_str())),
                _ => None,
            })
            .collect();
        srv.sort_by_key(|&(prio, _, _, _)| prio);
        srv
    }

    /// Extract all HTTPS / SVCB records from the Answer section sorted by priority ascending.
    pub fn https_records(&self) -> Vec<&SvcbRecord> {
        let mut recs: Vec<&SvcbRecord> = self
            .answers
            .iter()
            .filter_map(|rr| match &rr.rdata {
                DnsRdata::Https(rec) | DnsRdata::Svcb(rec) => Some(rec),
                _ => None,
            })
            .collect();
        recs.sort_by_key(|r| r.priority);
        recs
    }

    /// Extract the first SOA record from the Authority section (used for negative caching).
    pub fn authority_soa(&self) -> Option<(&DnsResourceRecord, &SoaRecord)> {
        self.authorities.iter().find_map(|rr| match &rr.rdata {
            DnsRdata::Soa(soa) => Some((rr, soa)),
            _ => None,
        })
    }

    /// Compute the effective minimum TTL across all Answer records.
    pub fn min_answer_ttl(&self) -> Option<u32> {
        self.answers.iter().map(|rr| rr.ttl).min()
    }

    /// Compute the negative caching TTL per RFC 2308 §5: `min(SOA.ttl, SOA.minimum)`.
    pub fn negative_cache_ttl(&self) -> Option<u32> {
        self.authority_soa()
            .map(|(rr, soa)| rr.ttl.min(soa.minimum))
    }
}

// ============================================================================
// RFC 4648 Base64URL (No Padding) for DoH GET (?dns=...)
// ============================================================================

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Encode bytes using RFC 4648 §5 Base64URL without `=` padding (required by RFC 8484 §4.1).
pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = (u32::from(input[i]) << 16)
            | (u32::from(input[i + 1]) << 8)
            | u32::from(input[i + 2]);
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
        out.push(BASE64URL_ALPHABET[(n & 0x3F) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = u32::from(input[i]) << 16;
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
    } else if rem == 2 {
        let n = (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8);
        out.push(BASE64URL_ALPHABET[((n >> 18) & 0x3F) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 12) & 0x3F) as usize] as char);
        out.push(BASE64URL_ALPHABET[((n >> 6) & 0x3F) as usize] as char);
    }
    out
}

/// Decode RFC 4648 §5 Base64URL (accepts unpadded or optionally `=`-padded input).
pub fn base64url_decode(input: &str) -> Result<Vec<u8>, DnsError> {
    let trimmed = input.trim_end_matches('=');
    if trimmed.len() % 4 == 1 {
        return Err(DnsError::InvalidBase64Url(
            "invalid base64url length (mod 4 == 1)".into(),
        ));
    }

    let mut out = Vec::with_capacity((trimmed.len() * 3) / 4);
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => {
                return Err(DnsError::InvalidBase64Url(format!(
                    "unexpected byte 0x{b:02X}"
                )));
            }
        };
        vals.push(v);
    }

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

// ============================================================================
// RFC 8484 DoH HTTP Framing & Upstream Config
// ============================================================================

/// HTTP method used for RFC 8484 DoH queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DohMethod {
    /// `POST /dns-query` with `Content-Type: application/dns-message` and raw wire body.
    Post,
    /// `GET /dns-query?dns=<base64url>` with `Accept: application/dns-message`.
    Get,
}

/// Configuration for a single DoH upstream endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DohUpstream {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub method: DohMethod,
    pub bootstrap_ips: Vec<std::net::IpAddr>,
    pub timeout_ms: u64,
}

impl DohUpstream {
    /// Cloudflare DoH (`https://cloudflare-dns.com/dns-query`).
    pub fn cloudflare(method: DohMethod) -> Self {
        Self {
            name: "cloudflare".into(),
            host: "cloudflare-dns.com".into(),
            port: 443,
            path: "/dns-query".into(),
            method,
            bootstrap_ips: vec![
                std::net::IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
                std::net::IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1)),
            ],
            timeout_ms: 3000,
        }
    }

    /// Google Public DNS DoH (`https://dns.google/dns-query`).
    pub fn google(method: DohMethod) -> Self {
        Self {
            name: "google".into(),
            host: "dns.google".into(),
            port: 443,
            path: "/dns-query".into(),
            method,
            bootstrap_ips: vec![
                std::net::IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
                std::net::IpAddr::V4(Ipv4Addr::new(8, 8, 4, 4)),
            ],
            timeout_ms: 3000,
        }
    }

    /// Quad9 DoH (`https://dns.quad9.net/dns-query`).
    pub fn quad9(method: DohMethod) -> Self {
        Self {
            name: "quad9".into(),
            host: "dns.quad9.net".into(),
            port: 443,
            path: "/dns-query".into(),
            method,
            bootstrap_ips: vec![std::net::IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9))],
            timeout_ms: 3000,
        }
    }

    /// Full URI string for this upstream.
    pub fn url(&self) -> String {
        if self.port == 443 {
            format!("https://{}{}", self.host, self.path)
        } else {
            format!("https://{}:{}{}", self.host, self.port, self.path)
        }
    }
}

/// Constructed RFC 8484 DoH HTTP request (ready for HTTP/1.1, HTTP/2, or HTTP/3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DohHttpRequest {
    pub method: DohMethod,
    pub host: String,
    pub path_and_query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl DohHttpRequest {
    /// Build an RFC 8484 HTTP request from an upstream config and wire-encoded DNS query.
    pub fn build(upstream: &DohUpstream, dns_wire: &[u8]) -> Self {
        match upstream.method {
            DohMethod::Post => Self {
                method: DohMethod::Post,
                host: upstream.host.clone(),
                path_and_query: upstream.path.clone(),
                headers: vec![
                    ("Host".into(), upstream.host.clone()),
                    ("Accept".into(), DOH_CONTENT_TYPE.into()),
                    ("Content-Type".into(), DOH_CONTENT_TYPE.into()),
                    ("Content-Length".into(), dns_wire.len().to_string()),
                ],
                body: dns_wire.to_vec(),
            },
            DohMethod::Get => {
                let encoded = base64url_encode(dns_wire);
                let sep = if upstream.path.contains('?') { '&' } else { '?' };
                let path_and_query = format!("{}{}dns={}", upstream.path, sep, encoded);
                Self {
                    method: DohMethod::Get,
                    host: upstream.host.clone(),
                    path_and_query,
                    headers: vec![
                        ("Host".into(), upstream.host.clone()),
                        ("Accept".into(), DOH_CONTENT_TYPE.into()),
                    ],
                    body: Vec::new(),
                }
            }
        }
    }

    /// Serialize this DoH request as HTTP/1.1 wire bytes.
    pub fn to_http1_bytes(&self) -> Vec<u8> {
        let method_str = match self.method {
            DohMethod::Post => "POST",
            DohMethod::Get => "GET",
        };
        let mut buf = format!("{} {} HTTP/1.1\r\n", method_str, self.path_and_query).into_bytes();
        for (k, v) in &self.headers {
            buf.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
        }
        buf.extend_from_slice(b"\r\n");
        buf.extend_from_slice(&self.body);
        buf
    }

    /// Extract the DNS wire payload from either a POST body or a GET `?dns=...` query string.
    pub fn extract_dns_wire(&self) -> Result<Vec<u8>, DnsError> {
        match self.method {
            DohMethod::Post => Ok(self.body.clone()),
            DohMethod::Get => {
                let query = self
                    .path_and_query
                    .split_once('?')
                    .map(|(_, q)| q)
                    .ok_or_else(|| {
                        DnsError::InvalidBase64Url("missing query string in DoH GET".into())
                    })?;
                for pair in query.split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        if k == "dns" {
                            return base64url_decode(v);
                        }
                    }
                }
                Err(DnsError::InvalidBase64Url(
                    "missing 'dns' parameter in DoH GET".into(),
                ))
            }
        }
    }
}

/// RFC 8484 DoH HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DohHttpResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub cache_control_max_age: Option<u32>,
    pub body: Vec<u8>,
}

impl DohHttpResponse {
    /// Validate status & content type and decode the DNS wire payload.
    pub fn decode_dns_message(&self) -> Result<DnsMessage, DnsError> {
        if self.status != 200 {
            return Err(DnsError::HttpError {
                status: self.status,
                message: format!("non-200 DoH response status {}", self.status),
            });
        }
        if let Some(ct) = &self.content_type {
            let media_type = ct.split(';').next().unwrap_or("").trim();
            if !media_type.eq_ignore_ascii_case(DOH_CONTENT_TYPE) {
                return Err(DnsError::HttpError {
                    status: self.status,
                    message: format!("unexpected DoH Content-Type: {ct}"),
                });
            }
        }
        DnsMessage::decode(&self.body)
    }

    /// Parse `max-age=<seconds>` from an HTTP `Cache-Control` header value.
    pub fn parse_cache_control_max_age(header_val: &str) -> Option<u32> {
        for directive in header_val.split(',') {
            let d = directive.trim();
            if let Some(rest) = d
                .strip_prefix("max-age=")
                .or_else(|| d.strip_prefix("MAX-AGE="))
            {
                if let Ok(secs) = rest.trim().trim_matches('"').parse::<u32>() {
                    return Some(secs);
                }
            }
        }
        None
    }
}

// ============================================================================
// TTL-Aware DNS Cache (with RFC 2308 Negative SOA Caching)
// ============================================================================

/// Lookup key for the DNS cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub qname: String,
    pub qtype: RecordType,
}

impl CacheKey {
    pub fn new(qname: &str, qtype: RecordType) -> Self {
        Self {
            qname: normalize_domain(qname),
            qtype,
        }
    }
}

/// Whether a cached DNS entry represents positive answers or a negative response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachedEntryKind {
    Positive(DnsMessage),
    Negative {
        rcode: DnsRcode,
        soa: Option<SoaRecord>,
    },
}

/// A single cached DNS entry with insertion/expiration timestamps.
#[derive(Debug, Clone)]
pub struct CacheEntry {
    pub kind: CachedEntryKind,
    pub inserted_at: Instant,
    pub expires_at: Instant,
    pub original_ttl: u32,
}

impl CacheEntry {
    pub fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }

    pub fn remaining_ttl(&self, now: Instant) -> u32 {
        if now >= self.expires_at {
            0
        } else {
            (self.expires_at - now).as_secs().min(u64::from(u32::MAX)) as u32
        }
    }
}

/// Statistics tracked by `DnsCache`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DnsCacheStats {
    pub positive_hits: u64,
    pub negative_hits: u64,
    pub misses: u64,
    pub expirations: u64,
    pub evictions: u64,
}

/// Bounded TTL-aware DNS cache supporting positive and RFC 2308 negative SOA caching.
pub struct DnsCache {
    entries: HashMap<CacheKey, CacheEntry>,
    lru_order: VecDeque<CacheKey>,
    max_entries: usize,
    min_ttl_secs: u32,
    max_ttl_secs: u32,
    default_negative_ttl_secs: u32,
    stats: DnsCacheStats,
}

impl DnsCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
            max_entries: max_entries.max(1),
            min_ttl_secs: DEFAULT_MIN_TTL_SECS,
            max_ttl_secs: DEFAULT_MAX_TTL_SECS,
            default_negative_ttl_secs: DEFAULT_NEGATIVE_TTL_SECS,
            stats: DnsCacheStats::default(),
        }
    }

    pub fn with_ttl_bounds(mut self, min_ttl: u32, max_ttl: u32) -> Self {
        self.min_ttl_secs = min_ttl;
        self.max_ttl_secs = max_ttl.max(min_ttl);
        self
    }

    pub fn stats(&self) -> &DnsCacheStats {
        &self.stats
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up `(qname, qtype)` at time `now`. Returns a cloned `DnsMessage` with adjusted TTLs
    /// for positive entries, or a synthesized negative `DnsMessage` for cached NXDOMAIN/NODATA.
    pub fn get(&mut self, qname: &str, qtype: RecordType, now: Instant) -> Option<CachedEntryKind> {
        let key = CacheKey::new(qname, qtype);
        let expired = match self.entries.get(&key) {
            Some(entry) => entry.is_expired(now),
            None => {
                self.stats.misses += 1;
                return None;
            }
        };

        if expired {
            self.entries.remove(&key);
            self.stats.expirations += 1;
            self.stats.misses += 1;
            return None;
        }

        let entry = self.entries.get(&key)?;
        let rem = entry.remaining_ttl(now);
        match &entry.kind {
            CachedEntryKind::Positive(msg) => {
                self.stats.positive_hits += 1;
                let mut cloned = msg.clone();
                for rr in &mut cloned.answers {
                    rr.ttl = rr.ttl.min(rem);
                }
                Some(CachedEntryKind::Positive(cloned))
            }
            CachedEntryKind::Negative { rcode, soa } => {
                self.stats.negative_hits += 1;
                Some(CachedEntryKind::Negative {
                    rcode: *rcode,
                    soa: soa.clone(),
                })
            }
        }
    }

    /// Insert a DNS response message into the cache (positive or negative per RFC 2308).
    pub fn insert_response(
        &mut self,
        qname: &str,
        qtype: RecordType,
        msg: &DnsMessage,
        http_max_age: Option<u32>,
        now: Instant,
    ) {
        let key = CacheKey::new(qname, qtype);

        // Only cache NoError or NxDomain responses.
        let (kind, raw_ttl) = match msg.header.rcode {
            DnsRcode::NoError if !msg.answers.is_empty() => {
                let dns_ttl = msg.min_answer_ttl().unwrap_or(self.min_ttl_secs);
                let ttl = match http_max_age {
                    Some(h) => dns_ttl.min(h),
                    None => dns_ttl,
                };
                (CachedEntryKind::Positive(msg.clone()), ttl)
            }
            DnsRcode::NxDomain | DnsRcode::NoError => {
                // Negative caching (NXDOMAIN or NODATA) per RFC 2308.
                let neg_ttl = msg
                    .negative_cache_ttl()
                    .unwrap_or(self.default_negative_ttl_secs);
                let ttl = match http_max_age {
                    Some(h) => neg_ttl.min(h),
                    None => neg_ttl,
                };
                let soa = msg.authority_soa().map(|(_, s)| s.clone());
                (
                    CachedEntryKind::Negative {
                        rcode: msg.header.rcode,
                        soa,
                    },
                    ttl,
                )
            }
            _ => return,
        };

        let clamped_ttl = raw_ttl.clamp(self.min_ttl_secs, self.max_ttl_secs);
        if clamped_ttl == 0 {
            return;
        }

        if !self.entries.contains_key(&key) {
            while self.entries.len() >= self.max_entries {
                if let Some(oldest) = self.lru_order.pop_front() {
                    if self.entries.remove(&oldest).is_some() {
                        self.stats.evictions += 1;
                    }
                } else {
                    break;
                }
            }
            self.lru_order.push_back(key.clone());
        }

        self.entries.insert(
            key,
            CacheEntry {
                kind,
                inserted_at: now,
                expires_at: now + Duration::from_secs(u64::from(clamped_ttl)),
                original_ttl: clamped_ttl,
            },
        );
    }

    /// Remove all expired entries as of `now`.
    pub fn purge_expired(&mut self, now: Instant) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, v| !v.is_expired(now));
        self.lru_order.retain(|k| self.entries.contains_key(k));
        let removed = before - self.entries.len();
        self.stats.expirations += removed as u64;
        removed
    }

    /// Invalidate all cached record types for a given domain.
    pub fn invalidate_domain(&mut self, domain: &str) {
        let norm = normalize_domain(domain);
        self.entries.retain(|k, _| k.qname != norm);
        self.lru_order.retain(|k| k.qname != norm);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
    }
}

// ============================================================================
// DoH Transport Trait & Multi-Upstream Failover Resolver
// ============================================================================

/// Pluggable transport for executing RFC 8484 DoH HTTP exchanges.
/// Keeps the resolver 100% testable offline and decoupled from any specific socket layer.
pub trait DohTransport {
    fn exchange(
        &self,
        upstream: &DohUpstream,
        request: &DohHttpRequest,
    ) -> Result<DohHttpResponse, DnsError>;
}

/// Per-upstream health & circuit-breaker state.
#[derive(Debug, Clone)]
pub struct UpstreamHealth {
    pub consecutive_failures: u32,
    pub total_requests: u64,
    pub total_failures: u64,
    pub cooldown_until: Option<Instant>,
    pub ewma_latency_ms: f64,
}

impl Default for UpstreamHealth {
    fn default() -> Self {
        Self {
            consecutive_failures: 0,
            total_requests: 0,
            total_failures: 0,
            cooldown_until: None,
            ewma_latency_ms: 0.0,
        }
    }
}

/// Aggregated host resolution result (dual-stack + RFC 9460 HTTPS/SVCB hints).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedEndpoints {
    pub canonical_name: String,
    pub ipv4: Vec<Ipv4Addr>,
    pub ipv6: Vec<Ipv6Addr>,
    pub https_records: Vec<SvcbRecord>,
    pub alpn_protocols: Vec<String>,
    pub supports_h3: bool,
    pub supports_h2: bool,
    pub ech_config: Option<Vec<u8>>,
}

/// RFC 8484 DNS-over-HTTPS resolver with TTL/negative caching and multi-upstream failover.
pub struct DohResolver<T: DohTransport> {
    upstreams: Vec<DohUpstream>,
    health: Vec<UpstreamHealth>,
    transport: T,
    cache: DnsCache,
    failure_threshold: u32,
    cooldown_duration: Duration,
    dnssec_ok: bool,
}

impl<T: DohTransport> DohResolver<T> {
    pub fn new(upstreams: Vec<DohUpstream>, transport: T) -> Self {
        let n = upstreams.len();
        Self {
            upstreams,
            health: vec![UpstreamHealth::default(); n],
            transport,
            cache: DnsCache::new(1024),
            failure_threshold: 3,
            cooldown_duration: Duration::from_secs(30),
            dnssec_ok: false,
        }
    }

    pub fn with_cache(mut self, cache: DnsCache) -> Self {
        self.cache = cache;
        self
    }

    pub fn with_circuit_breaker(mut self, failure_threshold: u32, cooldown: Duration) -> Self {
        self.failure_threshold = failure_threshold.max(1);
        self.cooldown_duration = cooldown;
        self
    }

    pub fn with_dnssec_ok(mut self, dnssec_ok: bool) -> Self {
        self.dnssec_ok = dnssec_ok;
        self
    }

    pub fn cache(&self) -> &DnsCache {
        &self.cache
    }

    pub fn cache_mut(&mut self) -> &mut DnsCache {
        &mut self.cache
    }

    pub fn upstream_health(&self) -> &[UpstreamHealth] {
        &self.health
    }

    /// Resolve a single `(qname, qtype)` using cache first, then multi-upstream failover.
    pub fn query(&mut self, qname: &str, qtype: RecordType) -> Result<DnsMessage, DnsError> {
        self.query_at(qname, qtype, Instant::now())
    }

    /// Deterministic-clock version of `query` for testing TTL expiry & circuit breakers.
    pub fn query_at(
        &mut self,
        qname: &str,
        qtype: RecordType,
        now: Instant,
    ) -> Result<DnsMessage, DnsError> {
        let norm = normalize_domain(qname);
        if let Some(cached) = self.cache.get(&norm, qtype, now) {
            return match cached {
                CachedEntryKind::Positive(msg) => Ok(msg),
                CachedEntryKind::Negative { rcode, soa } => {
                    let query = DnsMessage::new_doh_query(&norm, qtype, self.dnssec_ok);
                    let mut resp = DnsMessage::new_response(&query, rcode);
                    if let Some(s) = soa {
                        resp.authorities
                            .push(DnsResourceRecord::new(&norm, s.minimum, DnsRdata::Soa(s)));
                    }
                    Ok(resp)
                }
            };
        }

        if self.upstreams.is_empty() {
            return Err(DnsError::AllUpstreamsFailed(vec![
                "no DoH upstreams configured".into(),
            ]));
        }

        let query_msg = DnsMessage::new_doh_query(&norm, qtype, self.dnssec_ok);
        let wire = query_msg.encode()?;
        let mut errors = Vec::new();

        // Build candidate order: healthy upstreams first, then cooled-down ones as fallback.
        let mut candidates: Vec<usize> = (0..self.upstreams.len())
            .filter(|&i| {
                self.health[i]
                    .cooldown_until
                    .map_or(true, |until| now >= until)
            })
            .collect();
        if candidates.is_empty() {
            // If all upstreams are in cooldown, probe them all so we can recover.
            candidates = (0..self.upstreams.len()).collect();
        }

        for idx in candidates {
            let upstream = &self.upstreams[idx];
            let req = DohHttpRequest::build(upstream, &wire);
            self.health[idx].total_requests += 1;
            let start = Instant::now();

            match self.transport.exchange(upstream, &req) {
                Ok(http_resp) => match http_resp.decode_dns_message() {
                    Ok(dns_resp) => {
                        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
                        let h = &mut self.health[idx];
                        h.consecutive_failures = 0;
                        h.cooldown_until = None;
                        h.ewma_latency_ms = if h.ewma_latency_ms == 0.0 {
                            elapsed_ms
                        } else {
                            0.7 * h.ewma_latency_ms + 0.3 * elapsed_ms
                        };

                        if matches!(dns_resp.header.rcode, DnsRcode::ServFail | DnsRcode::Refused) {
                            errors.push(format!(
                                "{}: {:?}",
                                upstream.name, dns_resp.header.rcode
                            ));
                            h.total_failures += 1;
                            h.consecutive_failures += 1;
                            if h.consecutive_failures >= self.failure_threshold {
                                h.cooldown_until = Some(now + self.cooldown_duration);
                            }
                            continue;
                        }

                        self.cache.insert_response(
                            &norm,
                            qtype,
                            &dns_resp,
                            http_resp.cache_control_max_age,
                            now,
                        );
                        return Ok(dns_resp);
                    }
                    Err(e) => {
                        errors.push(format!("{}: {e}", upstream.name));
                        let h = &mut self.health[idx];
                        h.total_failures += 1;
                        h.consecutive_failures += 1;
                        if h.consecutive_failures >= self.failure_threshold {
                            h.cooldown_until = Some(now + self.cooldown_duration);
                        }
                    }
                },
                Err(e) => {
                    errors.push(format!("{}: {e}", upstream.name));
                    let h = &mut self.health[idx];
                    h.total_failures += 1;
                    h.consecutive_failures += 1;
                    if h.consecutive_failures >= self.failure_threshold {
                        h.cooldown_until = Some(now + self.cooldown_duration);
                    }
                }
            }
        }

        Err(DnsError::AllUpstreamsFailed(errors))
    }

    /// Resolve a hostname with CNAME chasing for `A`, `AAAA`, and `HTTPS` (RFC 9460) records.
    pub fn resolve_host(&mut self, host: &str) -> Result<ResolvedEndpoints, DnsError> {
        self.resolve_host_at(host, Instant::now())
    }

    pub fn resolve_host_at(
        &mut self,
        host: &str,
        now: Instant,
    ) -> Result<ResolvedEndpoints, DnsError> {
        let mut current = normalize_domain(host);
        let mut seen = Vec::new();
        let mut result = ResolvedEndpoints {
            canonical_name: current.clone(),
            ..ResolvedEndpoints::default()
        };

        // 1. Query A records (following CNAMEs if server only returned CNAME).
        for _ in 0..MAX_CNAME_DEPTH {
            seen.push(current.clone());
            let resp = self.query_at(&current, RecordType::A, now)?;
            let ips = resp.a_records();
            if !ips.is_empty() {
                result.ipv4 = ips;
                if let Some(last_cname) = resp.cname_records().last() {
                    result.canonical_name = normalize_domain(last_cname);
                }
                break;
            }
            if let Some(cname) = resp.cname_records().last() {
                let next = normalize_domain(cname);
                if seen.contains(&next) {
                    return Err(DnsError::CnameLoop(next));
                }
                current = next;
                result.canonical_name = current.clone();
            } else {
                break;
            }
        }

        // 2. Query AAAA records (best-effort; NODATA/NXDOMAIN is fine if IPv4 exists).
        if let Ok(resp6) = self.query_at(&result.canonical_name, RecordType::Aaaa, now) {
            result.ipv6 = resp6.aaaa_records();
        }

        // 3. Query HTTPS (RFC 9460) records for ALPN (h3/h2), IP hints, and ECH.
        if let Ok(resp_https) = self.query_at(&normalize_domain(host), RecordType::Https, now) {
            let recs: Vec<SvcbRecord> = resp_https.https_records().into_iter().cloned().collect();
            for rec in &recs {
                if !rec.is_alias_mode() {
                    for proto in rec.alpn_protocols() {
                        if !result.alpn_protocols.contains(proto) {
                            result.alpn_protocols.push(proto.clone());
                        }
                    }
                    if rec.supports_h3() {
                        result.supports_h3 = true;
                    }
                    if rec.supports_h2() {
                        result.supports_h2 = true;
                    }
                    if result.ech_config.is_none() {
                        if let Some(ech) = rec.ech_config() {
                            result.ech_config = Some(ech.to_vec());
                        }
                    }
                    // Merge IP hints if A/AAAA were empty.
                    if result.ipv4.is_empty() {
                        result.ipv4.extend_from_slice(rec.ipv4_hints());
                    }
                    if result.ipv6.is_empty() {
                        result.ipv6.extend_from_slice(rec.ipv6_hints());
                    }
                }
            }
            result.https_records = recs;
        }

        Ok(result)
    }
}

// ============================================================================
// In-Memory Mock DoH Transport (for Deterministic Testing & Local Zones)
// ============================================================================

/// Local zone-backed DoH transport that responds to wire POST & GET requests in-memory.
#[derive(Debug, Default, Clone)]
pub struct LocalZoneDohTransport {
    /// Map of `(upstream_name, qname, qtype)` -> response message (or simulated error).
    zones: BTreeMap<(String, String, RecordType), Result<DnsMessage, DnsError>>,
    /// Global fallback zones (matches any upstream name).
    global_zones: BTreeMap<(String, RecordType), Result<DnsMessage, DnsError>>,
}

impl LocalZoneDohTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_record(&mut self, qname: &str, qtype: RecordType, response: DnsMessage) {
        self.global_zones
            .insert((normalize_domain(qname), qtype), Ok(response));
    }

    pub fn add_upstream_record(
        &mut self,
        upstream_name: &str,
        qname: &str,
        qtype: RecordType,
        response: DnsMessage,
    ) {
        self.zones.insert(
            (upstream_name.to_string(), normalize_domain(qname), qtype),
            Ok(response),
        );
    }

    pub fn fail_upstream(&mut self, upstream_name: &str, qname: &str, qtype: RecordType, err: DnsError) {
        self.zones.insert(
            (upstream_name.to_string(), normalize_domain(qname), qtype),
            Err(err),
        );
    }
}

impl DohTransport for LocalZoneDohTransport {
    fn exchange(
        &self,
        upstream: &DohUpstream,
        request: &DohHttpRequest,
    ) -> Result<DohHttpResponse, DnsError> {
        let wire = request.extract_dns_wire()?;
        let query = DnsMessage::decode(&wire)?;
        let q = query
            .questions
            .first()
            .ok_or_else(|| DnsError::InvalidLength("DoH query has no question".into()))?;

        let key_specific = (upstream.name.clone(), q.qname.clone(), q.qtype);
        let key_global = (q.qname.clone(), q.qtype);

        let result = if let Some(r) = self.zones.get(&key_specific) {
            r.clone()
        } else if let Some(r) = self.global_zones.get(&key_global) {
            r.clone()
        } else {
            let resp = DnsMessage::new_response(&query, DnsRcode::NxDomain);
            Ok(resp)
        };

        let mut resp_msg = result?;
        resp_msg.header.id = query.header.id;
        let body = resp_msg.encode_compressed()?;
        Ok(DohHttpResponse {
            status: 200,
            content_type: Some(DOH_CONTENT_TYPE.into()),
            cache_control_max_age: resp_msg.min_answer_ttl(),
            body,
        })
    }
}
