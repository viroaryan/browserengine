//! Pure-Rust QUIC (RFC 9000), Loss/RTT & Congestion Control (RFC 9002),
//! HTTP/3 (RFC 9114), QPACK (RFC 9204) with 99-entry static table, and
//! HTTP/2 + HTTP/3 Origin Connection Coalescer (RFC 9113 §9.1.1 / RFC 9114 §3.3).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

// ============================================================================
// Constants
// ============================================================================

/// Maximum value representable in a QUIC 62-bit variable-length integer (RFC 9000 §16).
pub const MAX_VARINT: u64 = (1u64 << 62) - 1;

/// Maximum QUIC Connection ID length in bytes (RFC 9000 §17.2).
pub const MAX_CID_LEN: usize = 20;

/// QUIC v1 version identifier (RFC 9000).
pub const QUIC_VERSION_1: u32 = 0x0000_0001;

/// QUIC v2 version identifier (RFC 9369).
pub const QUIC_VERSION_2: u32 = 0x6b33_43cf;

/// RFC 9002 packet loss threshold (`kPacketThreshold`).
pub const K_PACKET_THRESHOLD: u64 = 3;

/// RFC 9002 initial RTT (`kInitialRtt = 333ms`).
pub const K_INITIAL_RTT_MS: u64 = 333;

/// RFC 9002 timer granularity (`kGranularity = 1ms`).
pub const K_GRANULARITY_MS: u64 = 1;

/// Default maximum datagram size (`max_datagram_size = 1200`).
pub const INITIAL_MAX_DATAGRAM_SIZE: u64 = 1200;

// ============================================================================
// Error Types
// ============================================================================

/// Errors from QUIC, HTTP/3, and QPACK wire codecs and state machines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicH3Error {
    UnexpectedEof,
    VarIntOverflow(u64),
    InvalidHeader(String),
    InvalidFrame(String),
    InvalidTransportParam(String),
    FlowControlViolation(String),
    StreamStateError(String),
    ProtocolViolation(String),
    H3Error(H3ErrorCode, String),
    QpackError(String),
}

impl fmt::Display for QuicH3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of QUIC/H3 buffer"),
            Self::VarIntOverflow(v) => write!(f, "QUIC varint overflow: {v} > {MAX_VARINT}"),
            Self::InvalidHeader(m) => write!(f, "invalid QUIC packet header: {m}"),
            Self::InvalidFrame(m) => write!(f, "invalid QUIC frame: {m}"),
            Self::InvalidTransportParam(m) => write!(f, "invalid QUIC transport parameter: {m}"),
            Self::FlowControlViolation(m) => write!(f, "QUIC flow control violation: {m}"),
            Self::StreamStateError(m) => write!(f, "QUIC stream state error: {m}"),
            Self::ProtocolViolation(m) => write!(f, "QUIC protocol violation: {m}"),
            Self::H3Error(code, m) => write!(f, "HTTP/3 error {code:?}: {m}"),
            Self::QpackError(m) => write!(f, "QPACK error: {m}"),
        }
    }
}

impl std::error::Error for QuicH3Error {}

// ============================================================================
// RFC 9000 §16: 62-Bit Variable-Length Integer Codec
// ============================================================================

/// Return the minimal encoded byte length (1, 2, 4, or 8) for a QUIC varint.
pub fn varint_len(v: u64) -> Result<usize, QuicH3Error> {
    if v < (1 << 6) {
        Ok(1)
    } else if v < (1 << 14) {
        Ok(2)
    } else if v < (1 << 30) {
        Ok(4)
    } else if v <= MAX_VARINT {
        Ok(8)
    } else {
        Err(QuicH3Error::VarIntOverflow(v))
    }
}

/// Encode a 62-bit QUIC variable-length integer into `out`.
pub fn encode_varint(v: u64, out: &mut Vec<u8>) -> Result<usize, QuicH3Error> {
    if v < (1 << 6) {
        out.push(v as u8);
        Ok(1)
    } else if v < (1 << 14) {
        let bytes = ((v as u16) | 0x4000).to_be_bytes();
        out.extend_from_slice(&bytes);
        Ok(2)
    } else if v < (1 << 30) {
        let bytes = ((v as u32) | 0x8000_0000).to_be_bytes();
        out.extend_from_slice(&bytes);
        Ok(4)
    } else if v <= MAX_VARINT {
        let bytes = (v | 0xC000_0000_0000_0000).to_be_bytes();
        out.extend_from_slice(&bytes);
        Ok(8)
    } else {
        Err(QuicH3Error::VarIntOverflow(v))
    }
}

/// Decode a QUIC variable-length integer from `buf` starting at `offset`.
/// Returns `(value, bytes_consumed)`.
pub fn decode_varint(buf: &[u8]) -> Result<(u64, usize), QuicH3Error> {
    if buf.is_empty() {
        return Err(QuicH3Error::UnexpectedEof);
    }
    let first = buf[0];
    let prefix = first >> 6;
    let len = 1usize << prefix;
    if buf.len() < len {
        return Err(QuicH3Error::UnexpectedEof);
    }
    let mut val = u64::from(first & 0x3F);
    for &b in &buf[1..len] {
        val = (val << 8) | u64::from(b);
    }
    Ok((val, len))
}

/// Cursor helper over an immutable byte slice.
struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn slice(&self) -> &'a [u8] {
        &self.buf[self.pos..]
    }

    fn read_u8(&mut self) -> Result<u8, QuicH3Error> {
        if self.pos >= self.buf.len() {
            return Err(QuicH3Error::UnexpectedEof);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_u32(&mut self) -> Result<u32, QuicH3Error> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], QuicH3Error> {
        if self.pos + n > self.buf.len() {
            return Err(QuicH3Error::UnexpectedEof);
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn read_varint(&mut self) -> Result<u64, QuicH3Error> {
        let (v, n) = decode_varint(self.slice())?;
        self.pos += n;
        Ok(v)
    }
}

// ============================================================================
// RFC 9000 §17: QUIC Packet Headers (Long / Short / Version Negotiation)
// ============================================================================

/// QUIC Connection Identifier (0..=20 bytes).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ConnectionId(Vec<u8>);

impl ConnectionId {
    pub fn new(bytes: Vec<u8>) -> Result<Self, QuicH3Error> {
        if bytes.len() > MAX_CID_LEN {
            return Err(QuicH3Error::InvalidHeader(format!(
                "CID length {} exceeds {}",
                bytes.len(),
                MAX_CID_LEN
            )));
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Long Header packet type (RFC 9000 §17.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LongHeaderType {
    Initial,
    ZeroRtt,
    Handshake,
    Retry,
}

impl LongHeaderType {
    fn from_bits(bits: u8) -> Self {
        match bits & 0x03 {
            0 => Self::Initial,
            1 => Self::ZeroRtt,
            2 => Self::Handshake,
            _ => Self::Retry,
        }
    }

    fn to_bits(self) -> u8 {
        match self {
            Self::Initial => 0,
            Self::ZeroRtt => 1,
            Self::Handshake => 2,
            Self::Retry => 3,
        }
    }
}

/// QUIC Long Header (Initial, 0-RTT, Handshake, Retry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongHeader {
    pub packet_type: LongHeaderType,
    pub version: u32,
    pub dcid: ConnectionId,
    pub scid: ConnectionId,
    /// Retry token (Initial packets only).
    pub token: Vec<u8>,
    /// Length of remaining payload (packet number + protected payload), not used for Retry.
    pub payload_length: u64,
    /// Decoded/truncated packet number (1..=4 bytes on wire), not used for Retry.
    pub packet_number: u32,
    /// Encoded packet number length in bytes (1..=4).
    pub pn_len: u8,
    /// Retry token + 16-byte integrity tag (Retry packets only).
    pub retry_token: Vec<u8>,
    pub retry_integrity_tag: [u8; 16],
}

/// QUIC Short Header (1-RTT, RFC 9000 §17.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortHeader {
    pub spin_bit: bool,
    pub key_phase: bool,
    pub dcid: ConnectionId,
    pub packet_number: u32,
    pub pn_len: u8,
}

/// Parsed QUIC Packet Header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicPacketHeader {
    Long(LongHeader),
    Short(ShortHeader),
    VersionNegotiation {
        dcid: ConnectionId,
        scid: ConnectionId,
        supported_versions: Vec<u32>,
    },
}

impl QuicPacketHeader {
    /// Encode a QUIC packet header into `out`.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), QuicH3Error> {
        match self {
            Self::Long(h) => {
                if h.packet_type == LongHeaderType::Retry {
                    let first = 0x80 | 0x40 | (h.packet_type.to_bits() << 4);
                    out.push(first);
                    out.extend_from_slice(&h.version.to_be_bytes());
                    out.push(h.dcid.len() as u8);
                    out.extend_from_slice(h.dcid.as_bytes());
                    out.push(h.scid.len() as u8);
                    out.extend_from_slice(h.scid.as_bytes());
                    out.extend_from_slice(&h.retry_token);
                    out.extend_from_slice(&h.retry_integrity_tag);
                    return Ok(());
                }

                if !(1..=4).contains(&h.pn_len) {
                    return Err(QuicH3Error::InvalidHeader(format!(
                        "invalid packet number length {}",
                        h.pn_len
                    )));
                }
                let first = 0x80 | 0x40 | (h.packet_type.to_bits() << 4) | (h.pn_len - 1);
                out.push(first);
                out.extend_from_slice(&h.version.to_be_bytes());
                out.push(h.dcid.len() as u8);
                out.extend_from_slice(h.dcid.as_bytes());
                out.push(h.scid.len() as u8);
                out.extend_from_slice(h.scid.as_bytes());

                if h.packet_type == LongHeaderType::Initial {
                    encode_varint(h.token.len() as u64, out)?;
                    out.extend_from_slice(&h.token);
                }

                encode_varint(h.payload_length, out)?;
                encode_packet_number_bytes(h.packet_number, h.pn_len, out);
                Ok(())
            }
            Self::Short(h) => {
                if !(1..=4).contains(&h.pn_len) {
                    return Err(QuicH3Error::InvalidHeader(format!(
                        "invalid packet number length {}",
                        h.pn_len
                    )));
                }
                let mut first = 0x40 | (h.pn_len - 1);
                if h.spin_bit {
                    first |= 0x20;
                }
                if h.key_phase {
                    first |= 0x04;
                }
                out.push(first);
                out.extend_from_slice(h.dcid.as_bytes());
                encode_packet_number_bytes(h.packet_number, h.pn_len, out);
                Ok(())
            }
            Self::VersionNegotiation {
                dcid,
                scid,
                supported_versions,
            } => {
                out.push(0x80 | 0x40);
                out.extend_from_slice(&0u32.to_be_bytes());
                out.push(dcid.len() as u8);
                out.extend_from_slice(dcid.as_bytes());
                out.push(scid.len() as u8);
                out.extend_from_slice(scid.as_bytes());
                for v in supported_versions {
                    out.extend_from_slice(&v.to_be_bytes());
                }
                Ok(())
            }
        }
    }

    /// Decode a QUIC packet header from `buf`.
    /// `local_cid_len` is required to parse Short (1-RTT) headers because they omit DCID length.
    /// Returns `(header, header_byte_len)`.
    pub fn decode(buf: &[u8], local_cid_len: usize) -> Result<(Self, usize), QuicH3Error> {
        let mut c = Cursor::new(buf);
        let first = c.read_u8()?;
        let is_long = (first & 0x80) != 0;

        if is_long {
            let version = c.read_u32()?;
            let dcid_len = usize::from(c.read_u8()?);
            let dcid = ConnectionId::new(c.read_bytes(dcid_len)?.to_vec())?;
            let scid_len = usize::from(c.read_u8()?);
            let scid = ConnectionId::new(c.read_bytes(scid_len)?.to_vec())?;

            if version == 0 {
                let mut versions = Vec::new();
                while c.remaining() >= 4 {
                    versions.push(c.read_u32()?);
                }
                return Ok((
                    Self::VersionNegotiation {
                        dcid,
                        scid,
                        supported_versions: versions,
                    },
                    c.pos,
                ));
            }

            if (first & 0x40) == 0 {
                return Err(QuicH3Error::InvalidHeader(
                    "fixed bit (0x40) not set in long header".into(),
                ));
            }

            let packet_type = LongHeaderType::from_bits((first >> 4) & 0x03);
            if packet_type == LongHeaderType::Retry {
                if c.remaining() < 16 {
                    return Err(QuicH3Error::InvalidHeader(
                        "Retry packet missing 16-byte integrity tag".into(),
                    ));
                }
                let tok_len = c.remaining() - 16;
                let retry_token = c.read_bytes(tok_len)?.to_vec();
                let tag_bytes = c.read_bytes(16)?;
                let mut retry_integrity_tag = [0u8; 16];
                retry_integrity_tag.copy_from_slice(tag_bytes);
                return Ok((
                    Self::Long(LongHeader {
                        packet_type,
                        version,
                        dcid,
                        scid,
                        token: Vec::new(),
                        payload_length: 0,
                        packet_number: 0,
                        pn_len: 0,
                        retry_token,
                        retry_integrity_tag,
                    }),
                    c.pos,
                ));
            }

            let token = if packet_type == LongHeaderType::Initial {
                let tlen = c.read_varint()? as usize;
                c.read_bytes(tlen)?.to_vec()
            } else {
                Vec::new()
            };

            let payload_length = c.read_varint()?;
            let pn_len = (first & 0x03) + 1;
            let pn_bytes = c.read_bytes(usize::from(pn_len))?;
            let packet_number = decode_packet_number_bytes(pn_bytes);

            Ok((
                Self::Long(LongHeader {
                    packet_type,
                    version,
                    dcid,
                    scid,
                    token,
                    payload_length,
                    packet_number,
                    pn_len,
                    retry_token: Vec::new(),
                    retry_integrity_tag: [0u8; 16],
                }),
                c.pos,
            ))
        } else {
            if (first & 0x40) == 0 {
                return Err(QuicH3Error::InvalidHeader(
                    "fixed bit (0x40) not set in short header".into(),
                ));
            }
            let spin_bit = (first & 0x20) != 0;
            let key_phase = (first & 0x04) != 0;
            let pn_len = (first & 0x03) + 1;
            let dcid = ConnectionId::new(c.read_bytes(local_cid_len)?.to_vec())?;
            let pn_bytes = c.read_bytes(usize::from(pn_len))?;
            let packet_number = decode_packet_number_bytes(pn_bytes);
            Ok((
                Self::Short(ShortHeader {
                    spin_bit,
                    key_phase,
                    dcid,
                    packet_number,
                    pn_len,
                }),
                c.pos,
            ))
        }
    }
}

fn encode_packet_number_bytes(pn: u32, pn_len: u8, out: &mut Vec<u8>) {
    let bytes = pn.to_be_bytes();
    let start = 4 - usize::from(pn_len);
    out.extend_from_slice(&bytes[start..]);
}

fn decode_packet_number_bytes(bytes: &[u8]) -> u32 {
    let mut val = 0u32;
    for &b in bytes {
        val = (val << 8) | u32::from(b);
    }
    val
}

/// RFC 9000 Appendix A.3: Reconstruct full 62-bit packet number from truncated wire value.
pub fn decode_packet_number(largest_pn: u64, truncated_pn: u32, pn_nbits: u8) -> u64 {
    let expected_pn = largest_pn + 1;
    let pn_win = 1u64 << pn_nbits;
    let pn_hwin = pn_win / 2;
    let pn_mask = pn_win - 1;
    let candidate_pn = (expected_pn & !pn_mask) | u64::from(truncated_pn);
    if candidate_pn + pn_hwin <= expected_pn && candidate_pn < (1u64 << 62) - pn_win {
        candidate_pn + pn_win
    } else if candidate_pn > expected_pn + pn_hwin && candidate_pn >= pn_win {
        candidate_pn - pn_win
    } else {
        candidate_pn
    }
}

// ============================================================================
// RFC 9000 §12: QUIC Frame Codec
// ============================================================================

/// ACK range pair `(gap, ack_range_length)` in RFC 9000 §19.3.1 wire format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AckRange {
    pub gap: u64,
    pub ack_range_len: u64,
}

/// Optional ECN counts carried in ACK_ECN (0x03) frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EcnCounts {
    pub ect0: u64,
    pub ect1: u64,
    pub ecn_ce: u64,
}

/// QUIC Frame (RFC 9000 §19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicFrame {
    Padding,
    Ping,
    Ack {
        largest_acked: u64,
        ack_delay: u64,
        first_ack_range: u64,
        ranges: Vec<AckRange>,
        ecn: Option<EcnCounts>,
    },
    ResetStream {
        stream_id: u64,
        app_error_code: u64,
        final_size: u64,
    },
    StopSending {
        stream_id: u64,
        app_error_code: u64,
    },
    Crypto {
        offset: u64,
        data: Vec<u8>,
    },
    NewToken {
        token: Vec<u8>,
    },
    Stream {
        stream_id: u64,
        offset: u64,
        fin: bool,
        data: Vec<u8>,
    },
    MaxData(u64),
    MaxStreamData {
        stream_id: u64,
        max_stream_data: u64,
    },
    MaxStreams {
        bidirectional: bool,
        max_streams: u64,
    },
    DataBlocked(u64),
    StreamDataBlocked {
        stream_id: u64,
        limit: u64,
    },
    StreamsBlocked {
        bidirectional: bool,
        limit: u64,
    },
    NewConnectionId {
        sequence_number: u64,
        retire_prior_to: u64,
        connection_id: ConnectionId,
        stateless_reset_token: [u8; 16],
    },
    RetireConnectionId(u64),
    PathChallenge([u8; 8]),
    PathResponse([u8; 8]),
    ConnectionClose {
        is_application: bool,
        error_code: u64,
        frame_type: Option<u64>,
        reason: String,
    },
    HandshakeDone,
}

impl QuicFrame {
    /// Encode a single QUIC frame into `out`.
    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), QuicH3Error> {
        match self {
            Self::Padding => out.push(0x00),
            Self::Ping => out.push(0x01),
            Self::Ack {
                largest_acked,
                ack_delay,
                first_ack_range,
                ranges,
                ecn,
            } => {
                out.push(if ecn.is_some() { 0x03 } else { 0x02 });
                encode_varint(*largest_acked, out)?;
                encode_varint(*ack_delay, out)?;
                encode_varint(ranges.len() as u64, out)?;
                encode_varint(*first_ack_range, out)?;
                for r in ranges {
                    encode_varint(r.gap, out)?;
                    encode_varint(r.ack_range_len, out)?;
                }
                if let Some(e) = ecn {
                    encode_varint(e.ect0, out)?;
                    encode_varint(e.ect1, out)?;
                    encode_varint(e.ecn_ce, out)?;
                }
            }
            Self::ResetStream {
                stream_id,
                app_error_code,
                final_size,
            } => {
                out.push(0x04);
                encode_varint(*stream_id, out)?;
                encode_varint(*app_error_code, out)?;
                encode_varint(*final_size, out)?;
            }
            Self::StopSending {
                stream_id,
                app_error_code,
            } => {
                out.push(0x05);
                encode_varint(*stream_id, out)?;
                encode_varint(*app_error_code, out)?;
            }
            Self::Crypto { offset, data } => {
                out.push(0x06);
                encode_varint(*offset, out)?;
                encode_varint(data.len() as u64, out)?;
                out.extend_from_slice(data);
            }
            Self::NewToken { token } => {
                out.push(0x07);
                encode_varint(token.len() as u64, out)?;
                out.extend_from_slice(token);
            }
            Self::Stream {
                stream_id,
                offset,
                fin,
                data,
            } => {
                let mut ftype = 0x08 | 0x02; // always include LEN bit for clean framing
                if *offset > 0 {
                    ftype |= 0x04;
                }
                if *fin {
                    ftype |= 0x01;
                }
                out.push(ftype);
                encode_varint(*stream_id, out)?;
                if *offset > 0 {
                    encode_varint(*offset, out)?;
                }
                encode_varint(data.len() as u64, out)?;
                out.extend_from_slice(data);
            }
            Self::MaxData(v) => {
                out.push(0x10);
                encode_varint(*v, out)?;
            }
            Self::MaxStreamData {
                stream_id,
                max_stream_data,
            } => {
                out.push(0x11);
                encode_varint(*stream_id, out)?;
                encode_varint(*max_stream_data, out)?;
            }
            Self::MaxStreams {
                bidirectional,
                max_streams,
            } => {
                out.push(if *bidirectional { 0x12 } else { 0x13 });
                encode_varint(*max_streams, out)?;
            }
            Self::DataBlocked(v) => {
                out.push(0x14);
                encode_varint(*v, out)?;
            }
            Self::StreamDataBlocked { stream_id, limit } => {
                out.push(0x15);
                encode_varint(*stream_id, out)?;
                encode_varint(*limit, out)?;
            }
            Self::StreamsBlocked {
                bidirectional,
                limit,
            } => {
                out.push(if *bidirectional { 0x16 } else { 0x17 });
                encode_varint(*limit, out)?;
            }
            Self::NewConnectionId {
                sequence_number,
                retire_prior_to,
                connection_id,
                stateless_reset_token,
            } => {
                out.push(0x18);
                encode_varint(*sequence_number, out)?;
                encode_varint(*retire_prior_to, out)?;
                out.push(connection_id.len() as u8);
                out.extend_from_slice(connection_id.as_bytes());
                out.extend_from_slice(stateless_reset_token);
            }
            Self::RetireConnectionId(seq) => {
                out.push(0x19);
                encode_varint(*seq, out)?;
            }
            Self::PathChallenge(data) => {
                out.push(0x1A);
                out.extend_from_slice(data);
            }
            Self::PathResponse(data) => {
                out.push(0x1B);
                out.extend_from_slice(data);
            }
            Self::ConnectionClose {
                is_application,
                error_code,
                frame_type,
                reason,
            } => {
                out.push(if *is_application { 0x1D } else { 0x1C });
                encode_varint(*error_code, out)?;
                if !*is_application {
                    encode_varint(frame_type.unwrap_or(0), out)?;
                }
                encode_varint(reason.len() as u64, out)?;
                out.extend_from_slice(reason.as_bytes());
            }
            Self::HandshakeDone => out.push(0x1E),
        }
        Ok(())
    }

    /// Decode a single QUIC frame from `buf`, returning `(frame, bytes_consumed)`.
    pub fn decode(buf: &[u8]) -> Result<(Self, usize), QuicH3Error> {
        let mut c = Cursor::new(buf);
        let ftype = c.read_varint()?;
        let frame = match ftype {
            0x00 => Self::Padding,
            0x01 => Self::Ping,
            0x02 | 0x03 => {
                let largest_acked = c.read_varint()?;
                let ack_delay = c.read_varint()?;
                let range_count = c.read_varint()? as usize;
                let first_ack_range = c.read_varint()?;
                let mut ranges = Vec::with_capacity(range_count.min(256));
                for _ in 0..range_count {
                    let gap = c.read_varint()?;
                    let ack_range_len = c.read_varint()?;
                    ranges.push(AckRange { gap, ack_range_len });
                }
                let ecn = if ftype == 0x03 {
                    Some(EcnCounts {
                        ect0: c.read_varint()?,
                        ect1: c.read_varint()?,
                        ecn_ce: c.read_varint()?,
                    })
                } else {
                    None
                };
                Self::Ack {
                    largest_acked,
                    ack_delay,
                    first_ack_range,
                    ranges,
                    ecn,
                }
            }
            0x04 => Self::ResetStream {
                stream_id: c.read_varint()?,
                app_error_code: c.read_varint()?,
                final_size: c.read_varint()?,
            },
            0x05 => Self::StopSending {
                stream_id: c.read_varint()?,
                app_error_code: c.read_varint()?,
            },
            0x06 => {
                let offset = c.read_varint()?;
                let len = c.read_varint()? as usize;
                let data = c.read_bytes(len)?.to_vec();
                Self::Crypto { offset, data }
            }
            0x07 => {
                let len = c.read_varint()? as usize;
                let token = c.read_bytes(len)?.to_vec();
                Self::NewToken { token }
            }
            0x08..=0x0F => {
                let has_off = (ftype & 0x04) != 0;
                let has_len = (ftype & 0x02) != 0;
                let fin = (ftype & 0x01) != 0;
                let stream_id = c.read_varint()?;
                let offset = if has_off { c.read_varint()? } else { 0 };
                let data = if has_len {
                    let len = c.read_varint()? as usize;
                    c.read_bytes(len)?.to_vec()
                } else {
                    let rem = c.remaining();
                    c.read_bytes(rem)?.to_vec()
                };
                Self::Stream {
                    stream_id,
                    offset,
                    fin,
                    data,
                }
            }
            0x10 => Self::MaxData(c.read_varint()?),
            0x11 => Self::MaxStreamData {
                stream_id: c.read_varint()?,
                max_stream_data: c.read_varint()?,
            },
            0x12 => Self::MaxStreams {
                bidirectional: true,
                max_streams: c.read_varint()?,
            },
            0x13 => Self::MaxStreams {
                bidirectional: false,
                max_streams: c.read_varint()?,
            },
            0x14 => Self::DataBlocked(c.read_varint()?),
            0x15 => Self::StreamDataBlocked {
                stream_id: c.read_varint()?,
                limit: c.read_varint()?,
            },
            0x16 => Self::StreamsBlocked {
                bidirectional: true,
                limit: c.read_varint()?,
            },
            0x17 => Self::StreamsBlocked {
                bidirectional: false,
                limit: c.read_varint()?,
            },
            0x18 => {
                let sequence_number = c.read_varint()?;
                let retire_prior_to = c.read_varint()?;
                let cid_len = usize::from(c.read_u8()?);
                let connection_id = ConnectionId::new(c.read_bytes(cid_len)?.to_vec())?;
                let tok = c.read_bytes(16)?;
                let mut stateless_reset_token = [0u8; 16];
                stateless_reset_token.copy_from_slice(tok);
                Self::NewConnectionId {
                    sequence_number,
                    retire_prior_to,
                    connection_id,
                    stateless_reset_token,
                }
            }
            0x19 => Self::RetireConnectionId(c.read_varint()?),
            0x1A => {
                let b = c.read_bytes(8)?;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(b);
                Self::PathChallenge(arr)
            }
            0x1B => {
                let b = c.read_bytes(8)?;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(b);
                Self::PathResponse(arr)
            }
            0x1C | 0x1D => {
                let is_application = ftype == 0x1D;
                let error_code = c.read_varint()?;
                let frame_type = if is_application {
                    None
                } else {
                    Some(c.read_varint()?)
                };
                let rlen = c.read_varint()? as usize;
                let reason = String::from_utf8_lossy(c.read_bytes(rlen)?).into_owned();
                Self::ConnectionClose {
                    is_application,
                    error_code,
                    frame_type,
                    reason,
                }
            }
            0x1E => Self::HandshakeDone,
            other => {
                return Err(QuicH3Error::InvalidFrame(format!(
                    "unknown QUIC frame type 0x{other:x}"
                )));
            }
        };
        Ok((frame, c.pos))
    }

    /// Decode all frames concatenated in a QUIC packet payload.
    pub fn decode_all(buf: &[u8]) -> Result<Vec<Self>, QuicH3Error> {
        let mut frames = Vec::new();
        let mut offset = 0;
        while offset < buf.len() {
            let (frame, used) = Self::decode(&buf[offset..])?;
            frames.push(frame);
            offset += used;
        }
        Ok(frames)
    }

    /// Whether this frame is ACK-eliciting per RFC 9002 §2.
    pub fn is_ack_eliciting(&self) -> bool {
        !matches!(
            self,
            Self::Padding | Self::Ack { .. } | Self::ConnectionClose { .. }
        )
    }
}

// ============================================================================
// RFC 9000 §2-4: Stream & Flow-Control State Machine
// ============================================================================

/// QUIC Stream Identifier with RFC 9000 §2.1 role/direction helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StreamId(pub u64);

impl StreamId {
    pub fn is_client_initiated(self) -> bool {
        (self.0 & 0x01) == 0
    }

    pub fn is_server_initiated(self) -> bool {
        (self.0 & 0x01) == 1
    }

    pub fn is_bidirectional(self) -> bool {
        (self.0 & 0x02) == 0
    }

    pub fn is_unidirectional(self) -> bool {
        (self.0 & 0x02) != 0
    }
}

/// Send-side stream state (RFC 9000 §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendStreamState {
    Ready,
    Send,
    DataSent,
    DataRecvd,
    ResetSent,
    ResetRecvd,
}

/// Receive-side stream state (RFC 9000 §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvStreamState {
    Recv,
    SizeKnown,
    DataRecvd,
    DataRead,
    ResetRecvd,
    ResetRead,
}

/// Per-stream reassembly buffer and flow-control state machine.
#[derive(Debug, Clone)]
pub struct QuicStream {
    pub id: StreamId,
    pub send_state: SendStreamState,
    pub recv_state: RecvStreamState,
    // Send side
    pub send_offset: u64,
    pub max_send_offset: u64,
    pub send_buf: VecDeque<u8>,
    pub send_fin: bool,
    // Receive side
    pub recv_read_offset: u64,
    pub recv_highest_offset: u64,
    pub max_recv_offset: u64,
    pub recv_window_size: u64,
    pub recv_final_size: Option<u64>,
    recv_chunks: BTreeMap<u64, Vec<u8>>,
    recv_contiguous: VecDeque<u8>,
}

impl QuicStream {
    pub fn new(id: StreamId, initial_max_send: u64, initial_max_recv: u64) -> Self {
        Self {
            id,
            send_state: SendStreamState::Ready,
            recv_state: RecvStreamState::Recv,
            send_offset: 0,
            max_send_offset: initial_max_send,
            send_buf: VecDeque::new(),
            send_fin: false,
            recv_read_offset: 0,
            recv_highest_offset: 0,
            max_recv_offset: initial_max_recv,
            recv_window_size: initial_max_recv,
            recv_final_size: None,
            recv_chunks: BTreeMap::new(),
            recv_contiguous: VecDeque::new(),
        }
    }

    /// Queue application data for sending.
    pub fn write(&mut self, data: &[u8], fin: bool) -> Result<usize, QuicH3Error> {
        if self.send_fin
            || matches!(
                self.send_state,
                SendStreamState::ResetSent | SendStreamState::ResetRecvd
            )
        {
            return Err(QuicH3Error::StreamStateError(
                "cannot write to finished or reset stream".into(),
            ));
        }
        self.send_buf.extend(data);
        if self.send_state == SendStreamState::Ready {
            self.send_state = SendStreamState::Send;
        }
        if fin {
            self.send_fin = true;
        }
        Ok(data.len())
    }

    /// Emit the next `STREAM` frame constrained by `max_payload` and both stream & connection flow control.
    pub fn emit_stream_frame(
        &mut self,
        max_payload: usize,
        conn_remaining: u64,
    ) -> Option<QuicFrame> {
        let stream_remaining = self.max_send_offset.saturating_sub(self.send_offset);
        let allowed = (max_payload as u64).min(stream_remaining).min(conn_remaining) as usize;

        if self.send_buf.is_empty() {
            if self.send_fin && self.send_state == SendStreamState::Send {
                self.send_state = SendStreamState::DataSent;
                return Some(QuicFrame::Stream {
                    stream_id: self.id.0,
                    offset: self.send_offset,
                    fin: true,
                    data: Vec::new(),
                });
            }
            return None;
        }

        if allowed == 0 {
            return None;
        }

        let take = allowed.min(self.send_buf.len());
        let data: Vec<u8> = self.send_buf.drain(..take).collect();
        let offset = self.send_offset;
        self.send_offset += take as u64;
        let fin = self.send_fin && self.send_buf.is_empty();
        if fin {
            self.send_state = SendStreamState::DataSent;
        }
        Some(QuicFrame::Stream {
            stream_id: self.id.0,
            offset,
            fin,
            data,
        })
    }

    /// Ingest an incoming `STREAM` frame, enforcing flow-control limits and final-size consistency.
    /// Returns the number of newly accounted highest-offset bytes (for connection-level flow control).
    pub fn on_stream_frame(
        &mut self,
        offset: u64,
        data: &[u8],
        fin: bool,
    ) -> Result<u64, QuicH3Error> {
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| QuicH3Error::FlowControlViolation("stream offset overflow".into()))?;

        if end > self.max_recv_offset {
            return Err(QuicH3Error::FlowControlViolation(format!(
                "stream {} exceeded max_recv_offset {} (got {})",
                self.id.0, self.max_recv_offset, end
            )));
        }

        if let Some(final_sz) = self.recv_final_size {
            if end > final_sz || (fin && end != final_sz) {
                return Err(QuicH3Error::ProtocolViolation(format!(
                    "stream {} final size mismatch: expected {}, got {}",
                    self.id.0, final_sz, end
                )));
            }
        } else if fin {
            if end < self.recv_highest_offset {
                return Err(QuicH3Error::ProtocolViolation(
                    "FIN offset smaller than previously received data".into(),
                ));
            }
            self.recv_final_size = Some(end);
            self.recv_state = RecvStreamState::SizeKnown;
        }

        let newly_advanced = end.saturating_sub(self.recv_highest_offset);
        if end > self.recv_highest_offset {
            self.recv_highest_offset = end;
        }

        // Trim any prefix already delivered to contiguous buffer.
        let contiguous_end = self.recv_read_offset + self.recv_contiguous.len() as u64;
        if end > contiguous_end {
            let skip = contiguous_end.saturating_sub(offset) as usize;
            let insert_off = offset + skip as u64;
            let slice = &data[skip..];
            if !slice.is_empty() {
                self.recv_chunks
                    .entry(insert_off)
                    .and_modify(|existing| {
                        if slice.len() > existing.len() {
                            *existing = slice.to_vec();
                        }
                    })
                    .or_insert_with(|| slice.to_vec());
            }
        }

        // Drain any now-contiguous chunks into `recv_contiguous`.
        loop {
            let next_needed = self.recv_read_offset + self.recv_contiguous.len() as u64;
            let Some((&chunk_off, _)) = self.recv_chunks.iter().next() else {
                break;
            };
            if chunk_off > next_needed {
                break;
            }
            let chunk = self.recv_chunks.remove(&chunk_off).unwrap();
            let chunk_end = chunk_off + chunk.len() as u64;
            if chunk_end > next_needed {
                let trim = (next_needed - chunk_off) as usize;
                self.recv_contiguous.extend(&chunk[trim..]);
            }
        }

        if let Some(final_sz) = self.recv_final_size {
            if self.recv_read_offset + self.recv_contiguous.len() as u64 == final_sz {
                self.recv_state = RecvStreamState::DataRecvd;
            }
        }

        Ok(newly_advanced)
    }

    /// Read ordered, reassembled bytes from the stream.
    /// Returns `(bytes_read, optional_max_stream_data_update)`.
    pub fn read(&mut self, max_len: usize) -> (Vec<u8>, Option<QuicFrame>) {
        let take = max_len.min(self.recv_contiguous.len());
        let data: Vec<u8> = self.recv_contiguous.drain(..take).collect();
        self.recv_read_offset += take as u64;

        if self.recv_state == RecvStreamState::DataRecvd && self.recv_contiguous.is_empty() {
            self.recv_state = RecvStreamState::DataRead;
        }

        // Auto-tune receive window when >= 50% consumed.
        let remaining_window = self.max_recv_offset.saturating_sub(self.recv_read_offset);
        let update = if remaining_window < self.recv_window_size / 2
            && self.recv_final_size.is_none()
        {
            self.max_recv_offset = self.recv_read_offset + self.recv_window_size;
            Some(QuicFrame::MaxStreamData {
                stream_id: self.id.0,
                max_stream_data: self.max_recv_offset,
            })
        } else {
            None
        };

        (data, update)
    }

    /// Apply a peer `MAX_STREAM_DATA` update.
    pub fn on_max_stream_data(&mut self, new_max: u64) {
        if new_max > self.max_send_offset {
            self.max_send_offset = new_max;
        }
    }
}

/// Connection-level QUIC flow control & stream concurrency limits.
#[derive(Debug, Clone)]
pub struct ConnectionFlowControl {
    pub local_max_data: u64,
    pub local_recv_data: u64,
    pub peer_max_data: u64,
    pub local_sent_data: u64,
    pub peer_max_streams_bidi: u64,
    pub peer_max_streams_uni: u64,
}

impl Default for ConnectionFlowControl {
    fn default() -> Self {
        Self {
            local_max_data: 1_048_576,
            local_recv_data: 0,
            peer_max_data: 1_048_576,
            local_sent_data: 0,
            peer_max_streams_bidi: 100,
            peer_max_streams_uni: 100,
        }
    }
}

impl ConnectionFlowControl {
    pub fn remaining_send_window(&self) -> u64 {
        self.peer_max_data.saturating_sub(self.local_sent_data)
    }

    pub fn record_sent(&mut self, bytes: u64) -> Result<(), QuicH3Error> {
        let next = self.local_sent_data + bytes;
        if next > self.peer_max_data {
            return Err(QuicH3Error::FlowControlViolation(
                "connection send window exceeded".into(),
            ));
        }
        self.local_sent_data = next;
        Ok(())
    }

    pub fn record_received(&mut self, newly_advanced: u64) -> Result<(), QuicH3Error> {
        let next = self.local_recv_data + newly_advanced;
        if next > self.local_max_data {
            return Err(QuicH3Error::FlowControlViolation(
                "connection receive window exceeded".into(),
            ));
        }
        self.local_recv_data = next;
        Ok(())
    }
}

/// QUIC Transport Parameters (RFC 9000 §18.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicTransportParams {
    pub max_idle_timeout_ms: u64,
    pub max_udp_payload_size: u64,
    pub initial_max_data: u64,
    pub initial_max_stream_data_bidi_local: u64,
    pub initial_max_stream_data_bidi_remote: u64,
    pub initial_max_stream_data_uni: u64,
    pub initial_max_streams_bidi: u64,
    pub initial_max_streams_uni: u64,
    pub ack_delay_exponent: u64,
    pub max_ack_delay_ms: u64,
    pub disable_active_migration: bool,
    pub active_connection_id_limit: u64,
    pub initial_source_connection_id: Option<ConnectionId>,
}

impl Default for QuicTransportParams {
    fn default() -> Self {
        Self {
            max_idle_timeout_ms: 30_000,
            max_udp_payload_size: 65_527,
            initial_max_data: 1_048_576,
            initial_max_stream_data_bidi_local: 262_144,
            initial_max_stream_data_bidi_remote: 262_144,
            initial_max_stream_data_uni: 262_144,
            initial_max_streams_bidi: 100,
            initial_max_streams_uni: 100,
            ack_delay_exponent: 3,
            max_ack_delay_ms: 25,
            disable_active_migration: false,
            active_connection_id_limit: 2,
            initial_source_connection_id: None,
        }
    }
}

impl QuicTransportParams {
    pub fn encode(&self) -> Result<Vec<u8>, QuicH3Error> {
        let mut out = Vec::new();
        let write_varint_param =
            |id: u64, val: u64, buf: &mut Vec<u8>| -> Result<(), QuicH3Error> {
                encode_varint(id, buf)?;
                encode_varint(varint_len(val)? as u64, buf)?;
                encode_varint(val, buf)?;
                Ok(())
            };

        write_varint_param(0x01, self.max_idle_timeout_ms, &mut out)?;
        write_varint_param(0x03, self.max_udp_payload_size, &mut out)?;
        write_varint_param(0x04, self.initial_max_data, &mut out)?;
        write_varint_param(0x05, self.initial_max_stream_data_bidi_local, &mut out)?;
        write_varint_param(0x06, self.initial_max_stream_data_bidi_remote, &mut out)?;
        write_varint_param(0x07, self.initial_max_stream_data_uni, &mut out)?;
        write_varint_param(0x08, self.initial_max_streams_bidi, &mut out)?;
        write_varint_param(0x09, self.initial_max_streams_uni, &mut out)?;
        write_varint_param(0x0a, self.ack_delay_exponent, &mut out)?;
        write_varint_param(0x0b, self.max_ack_delay_ms, &mut out)?;
        if self.disable_active_migration {
            encode_varint(0x0c, &mut out)?;
            encode_varint(0, &mut out)?;
        }
        write_varint_param(0x0e, self.active_connection_id_limit, &mut out)?;
        if let Some(cid) = &self.initial_source_connection_id {
            encode_varint(0x0f, &mut out)?;
            encode_varint(cid.len() as u64, &mut out)?;
            out.extend_from_slice(cid.as_bytes());
        }
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> Result<Self, QuicH3Error> {
        let mut c = Cursor::new(buf);
        let mut p = Self::default();
        while c.remaining() > 0 {
            let id = c.read_varint()?;
            let len = c.read_varint()? as usize;
            let val_bytes = c.read_bytes(len)?;
            match id {
                0x01 => p.max_idle_timeout_ms = decode_varint(val_bytes)?.0,
                0x03 => p.max_udp_payload_size = decode_varint(val_bytes)?.0,
                0x04 => p.initial_max_data = decode_varint(val_bytes)?.0,
                0x05 => p.initial_max_stream_data_bidi_local = decode_varint(val_bytes)?.0,
                0x06 => p.initial_max_stream_data_bidi_remote = decode_varint(val_bytes)?.0,
                0x07 => p.initial_max_stream_data_uni = decode_varint(val_bytes)?.0,
                0x08 => p.initial_max_streams_bidi = decode_varint(val_bytes)?.0,
                0x09 => p.initial_max_streams_uni = decode_varint(val_bytes)?.0,
                0x0a => p.ack_delay_exponent = decode_varint(val_bytes)?.0,
                0x0b => p.max_ack_delay_ms = decode_varint(val_bytes)?.0,
                0x0c => {
                    if !val_bytes.is_empty() {
                        return Err(QuicH3Error::InvalidTransportParam(
                            "disable_active_migration must be zero-length".into(),
                        ));
                    }
                    p.disable_active_migration = true;
                }
                0x0e => p.active_connection_id_limit = decode_varint(val_bytes)?.0,
                0x0f => {
                    p.initial_source_connection_id =
                        Some(ConnectionId::new(val_bytes.to_vec())?);
                }
                _ => {} // ignore unknown transport params per RFC 9000 §18.1
            }
        }
        Ok(p)
    }
}

/// QUIC connection lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuicConnState {
    Initial,
    Handshake,
    Established,
    Closing,
    Draining,
    Closed,
}

/// High-level QUIC connection managing streams, flow control, and transport parameters.
pub struct QuicConnection {
    pub is_client: bool,
    pub state: QuicConnState,
    pub local_params: QuicTransportParams,
    pub peer_params: QuicTransportParams,
    pub flow_control: ConnectionFlowControl,
    pub streams: BTreeMap<StreamId, QuicStream>,
    next_bidi_id: u64,
    next_uni_id: u64,
}

impl QuicConnection {
    pub fn new(is_client: bool, local_params: QuicTransportParams) -> Self {
        let fc = ConnectionFlowControl {
            local_max_data: local_params.initial_max_data,
            ..ConnectionFlowControl::default()
        };
        Self {
            is_client,
            state: QuicConnState::Initial,
            local_params,
            peer_params: QuicTransportParams::default(),
            flow_control: fc,
            streams: BTreeMap::new(),
            next_bidi_id: if is_client { 0 } else { 1 },
            next_uni_id: if is_client { 2 } else { 3 },
        }
    }

    pub fn apply_peer_params(&mut self, peer: QuicTransportParams) {
        self.flow_control.peer_max_data = peer.initial_max_data;
        self.flow_control.peer_max_streams_bidi = peer.initial_max_streams_bidi;
        self.flow_control.peer_max_streams_uni = peer.initial_max_streams_uni;
        self.peer_params = peer;
    }

    /// Open a new locally-initiated bidirectional or unidirectional stream.
    pub fn open_stream(&mut self, bidirectional: bool) -> Result<StreamId, QuicH3Error> {
        let id = if bidirectional {
            let count = self.next_bidi_id / 4;
            if count >= self.flow_control.peer_max_streams_bidi {
                return Err(QuicH3Error::FlowControlViolation(
                    "peer max bidirectional streams reached".into(),
                ));
            }
            let sid = StreamId(self.next_bidi_id);
            self.next_bidi_id += 4;
            sid
        } else {
            let count = self.next_uni_id / 4;
            if count >= self.flow_control.peer_max_streams_uni {
                return Err(QuicH3Error::FlowControlViolation(
                    "peer max unidirectional streams reached".into(),
                ));
            }
            let sid = StreamId(self.next_uni_id);
            self.next_uni_id += 4;
            sid
        };

        let max_send = if bidirectional {
            self.peer_params.initial_max_stream_data_bidi_remote
        } else {
            self.peer_params.initial_max_stream_data_uni
        };
        let max_recv = if bidirectional {
            self.local_params.initial_max_stream_data_bidi_local
        } else {
            0
        };
        self.streams.insert(id, QuicStream::new(id, max_send, max_recv));
        Ok(id)
    }

    /// Process a received QUIC frame, updating stream/flow-control/connection state.
    pub fn handle_frame(&mut self, frame: &QuicFrame) -> Result<(), QuicH3Error> {
        match frame {
            QuicFrame::Stream {
                stream_id,
                offset,
                fin,
                data,
            } => {
                let sid = StreamId(*stream_id);
                let max_recv = if sid.is_bidirectional() {
                    self.local_params.initial_max_stream_data_bidi_remote
                } else {
                    self.local_params.initial_max_stream_data_uni
                };
                let max_send = if sid.is_bidirectional() {
                    self.peer_params.initial_max_stream_data_bidi_local
                } else {
                    0
                };
                let stream = self
                    .streams
                    .entry(sid)
                    .or_insert_with(|| QuicStream::new(sid, max_send, max_recv));
                let newly_advanced = stream.on_stream_frame(*offset, data, *fin)?;
                self.flow_control.record_received(newly_advanced)?;
            }
            QuicFrame::MaxData(v) => {
                if *v > self.flow_control.peer_max_data {
                    self.flow_control.peer_max_data = *v;
                }
            }
            QuicFrame::MaxStreamData {
                stream_id,
                max_stream_data,
            } => {
                if let Some(s) = self.streams.get_mut(&StreamId(*stream_id)) {
                    s.on_max_stream_data(*max_stream_data);
                }
            }
            QuicFrame::MaxStreams {
                bidirectional,
                max_streams,
            } => {
                if *bidirectional {
                    self.flow_control.peer_max_streams_bidi =
                        self.flow_control.peer_max_streams_bidi.max(*max_streams);
                } else {
                    self.flow_control.peer_max_streams_uni =
                        self.flow_control.peer_max_streams_uni.max(*max_streams);
                }
            }
            QuicFrame::HandshakeDone => {
                if self.state != QuicConnState::Closed {
                    self.state = QuicConnState::Established;
                }
            }
            QuicFrame::ConnectionClose { .. } => {
                self.state = QuicConnState::Draining;
            }
            _ => {}
        }
        Ok(())
    }
}

// ============================================================================
// RFC 9002: RTT Estimator, Loss Detection & NewReno Congestion Control
// ============================================================================

/// QUIC Packet Number Space (RFC 9000 §12.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketNumberSpace {
    Initial,
    Handshake,
    ApplicationData,
}

/// RFC 9002 §5 RTT Estimator.
#[derive(Debug, Clone)]
pub struct RttEstimator {
    pub latest_rtt: Duration,
    pub smoothed_rtt: Duration,
    pub rttvar: Duration,
    pub min_rtt: Duration,
    pub first_rtt_sample: bool,
    pub max_ack_delay: Duration,
}

impl Default for RttEstimator {
    fn default() -> Self {
        let initial = Duration::from_millis(K_INITIAL_RTT_MS);
        Self {
            latest_rtt: initial,
            smoothed_rtt: initial,
            rttvar: initial / 2,
            min_rtt: Duration::MAX,
            first_rtt_sample: false,
            max_ack_delay: Duration::from_millis(25),
        }
    }
}

impl RttEstimator {
    /// Update RTT statistics on a newly acknowledged packet (RFC 9002 §5.3).
    pub fn update(&mut self, latest_rtt: Duration, ack_delay: Duration, handshake_confirmed: bool) {
        self.latest_rtt = latest_rtt;
        if !self.first_rtt_sample {
            self.min_rtt = latest_rtt;
            self.smoothed_rtt = latest_rtt;
            self.rttvar = latest_rtt / 2;
            self.first_rtt_sample = true;
            return;
        }

        if latest_rtt < self.min_rtt {
            self.min_rtt = latest_rtt;
        }

        let effective_delay = if handshake_confirmed {
            ack_delay.min(self.max_ack_delay)
        } else {
            ack_delay
        };

        let mut adjusted_rtt = latest_rtt;
        if latest_rtt >= self.min_rtt + effective_delay {
            adjusted_rtt = latest_rtt - effective_delay;
        }

        let rtt_sample_diff = if self.smoothed_rtt >= adjusted_rtt {
            self.smoothed_rtt - adjusted_rtt
        } else {
            adjusted_rtt - self.smoothed_rtt
        };

        // rttvar = 3/4 * rttvar + 1/4 * |smoothed_rtt - adjusted_rtt|
        self.rttvar = (self.rttvar * 3 + rtt_sample_diff) / 4;
        // smoothed_rtt = 7/8 * smoothed_rtt + 1/8 * adjusted_rtt
        self.smoothed_rtt = (self.smoothed_rtt * 7 + adjusted_rtt) / 8;
    }

    /// Probe Timeout (PTO) duration per RFC 9002 §6.2.1.
    pub fn pto_duration(&self, include_max_ack_delay: bool) -> Duration {
        let gran = Duration::from_millis(K_GRANULARITY_MS);
        let var_term = (self.rttvar * 4).max(gran);
        let base = self.smoothed_rtt + var_term;
        if include_max_ack_delay {
            base + self.max_ack_delay
        } else {
            base
        }
    }

    /// Loss delay threshold `max(9/8 * max(latest_rtt, smoothed_rtt), kGranularity)` (RFC 9002 §6.1.2).
    pub fn loss_delay(&self) -> Duration {
        let max_rtt = self.latest_rtt.max(self.smoothed_rtt);
        let nine_eighths = (max_rtt * 9) / 8;
        nine_eighths.max(Duration::from_millis(K_GRANULARITY_MS))
    }
}

/// Metadata for a sent packet tracked by RFC 9002 loss detection.
#[derive(Debug, Clone)]
pub struct SentPacket {
    pub pn: u64,
    pub sent_time_ms: u64,
    pub sent_bytes: u64,
    pub ack_eliciting: bool,
    pub in_flight: bool,
}

/// RFC 9002 §7 NewReno Congestion Controller.
#[derive(Debug, Clone)]
pub struct CongestionController {
    pub max_datagram_size: u64,
    pub cwnd: u64,
    pub ssthresh: u64,
    pub bytes_in_flight: u64,
    pub recovery_start_time_ms: Option<u64>,
}

impl Default for CongestionController {
    fn default() -> Self {
        let mds = INITIAL_MAX_DATAGRAM_SIZE;
        Self {
            max_datagram_size: mds,
            cwnd: (10 * mds).max(2 * mds),
            ssthresh: u64::MAX,
            bytes_in_flight: 0,
            recovery_start_time_ms: None,
        }
    }
}

impl CongestionController {
    pub fn minimum_window(&self) -> u64 {
        2 * self.max_datagram_size
    }

    pub fn can_send(&self, bytes: u64) -> bool {
        self.bytes_in_flight + bytes <= self.cwnd
    }

    pub fn on_packet_sent(&mut self, bytes: u64) {
        self.bytes_in_flight += bytes;
    }

    pub fn on_packet_acked(&mut self, pkt: &SentPacket) {
        if pkt.in_flight {
            self.bytes_in_flight = self.bytes_in_flight.saturating_sub(pkt.sent_bytes);
        }
        let in_recovery = self
            .recovery_start_time_ms
            .map_or(false, |t| pkt.sent_time_ms <= t);
        if in_recovery {
            return;
        }
        if self.cwnd < self.ssthresh {
            // Slow start
            self.cwnd += pkt.sent_bytes;
        } else {
            // Congestion avoidance
            let inc = (self.max_datagram_size * pkt.sent_bytes) / self.cwnd.max(1);
            self.cwnd += inc.max(1);
        }
    }

    pub fn on_packets_lost(&mut self, lost: &[SentPacket], now_ms: u64) {
        let mut max_sent_time = 0u64;
        for pkt in lost {
            if pkt.in_flight {
                self.bytes_in_flight = self.bytes_in_flight.saturating_sub(pkt.sent_bytes);
            }
            if pkt.sent_time_ms > max_sent_time {
                max_sent_time = pkt.sent_time_ms;
            }
        }
        if max_sent_time == 0 {
            return;
        }
        let already_in_recovery = self
            .recovery_start_time_ms
            .map_or(false, |t| max_sent_time <= t);
        if !already_in_recovery {
            self.recovery_start_time_ms = Some(now_ms);
            self.cwnd = (self.cwnd / 2).max(self.minimum_window());
            self.ssthresh = self.cwnd;
        }
    }

    pub fn on_persistent_congestion(&mut self) {
        self.cwnd = self.minimum_window();
        self.recovery_start_time_ms = None;
    }
}

/// RFC 9002 Loss Detector combining RTT estimation, packet/time threshold loss detection, and NewReno CC.
#[derive(Debug, Clone, Default)]
pub struct LossDetector {
    pub rtt: RttEstimator,
    pub cc: CongestionController,
    pub sent_packets: BTreeMap<u64, SentPacket>,
    pub largest_acked: Option<u64>,
    pub loss_time_ms: Option<u64>,
    pub pto_count: u32,
}

impl LossDetector {
    pub fn on_packet_sent(&mut self, pkt: SentPacket) {
        if pkt.in_flight {
            self.cc.on_packet_sent(pkt.sent_bytes);
        }
        self.sent_packets.insert(pkt.pn, pkt);
    }

    /// Process an ACK covering `acked_pns` with `ack_delay_ms` at timestamp `now_ms`.
    /// Returns the list of packets declared lost.
    pub fn on_ack_received(
        &mut self,
        acked_pns: &[u64],
        ack_delay_ms: u64,
        now_ms: u64,
        handshake_confirmed: bool,
    ) -> Vec<SentPacket> {
        let mut newly_acked = Vec::new();
        let mut largest_newly_acked: Option<SentPacket> = None;

        for &pn in acked_pns {
            if let Some(pkt) = self.sent_packets.remove(&pn) {
                self.largest_acked = Some(self.largest_acked.map_or(pn, |l| l.max(pn)));
                if largest_newly_acked
                    .as_ref()
                    .map_or(true, |cur| pkt.pn > cur.pn)
                {
                    largest_newly_acked = Some(pkt.clone());
                }
                newly_acked.push(pkt);
            }
        }

        if newly_acked.is_empty() {
            return Vec::new();
        }

        if let Some(largest) = &largest_newly_acked {
            if largest.ack_eliciting && now_ms >= largest.sent_time_ms {
                let latest_rtt = Duration::from_millis(now_ms - largest.sent_time_ms);
                self.rtt.update(
                    latest_rtt,
                    Duration::from_millis(ack_delay_ms),
                    handshake_confirmed,
                );
            }
        }

        for pkt in &newly_acked {
            self.cc.on_packet_acked(pkt);
        }
        self.pto_count = 0;

        let lost = self.detect_lost_packets(now_ms);
        if !lost.is_empty() {
            self.cc.on_packets_lost(&lost, now_ms);
        }
        lost
    }

    /// Detect packets lost by packet threshold (`kPacketThreshold = 3`) or time threshold (`9/8 * RTT`).
    pub fn detect_lost_packets(&mut self, now_ms: u64) -> Vec<SentPacket> {
        let Some(largest_acked) = self.largest_acked else {
            return Vec::new();
        };

        let loss_delay_ms = self.rtt.loss_delay().as_millis() as u64;
        let lost_send_time = now_ms.saturating_sub(loss_delay_ms);
        let mut lost_pns = Vec::new();
        let mut earliest_loss_time: Option<u64> = None;

        for (&pn, pkt) in &self.sent_packets {
            if pn > largest_acked {
                continue;
            }
            if pkt.sent_time_ms <= lost_send_time || largest_acked >= pn + K_PACKET_THRESHOLD {
                lost_pns.push(pn);
            } else {
                let t = pkt.sent_time_ms + loss_delay_ms;
                earliest_loss_time = Some(earliest_loss_time.map_or(t, |cur| cur.min(t)));
            }
        }

        self.loss_time_ms = earliest_loss_time;
        let mut lost = Vec::with_capacity(lost_pns.len());
        for pn in lost_pns {
            if let Some(pkt) = self.sent_packets.remove(&pn) {
                lost.push(pkt);
            }
        }
        lost
    }

    /// Compute the next loss-detection or PTO timer deadline in ms.
    pub fn next_timer_ms(&self, now_ms: u64) -> Option<u64> {
        if let Some(lt) = self.loss_time_ms {
            return Some(lt);
        }
        if self.sent_packets.values().any(|p| p.ack_eliciting) {
            let pto = self.rtt.pto_duration(true).as_millis() as u64;
            let backoff = 1u64 << self.pto_count.min(10);
            Some(now_ms + pto * backoff)
        } else {
            None
        }
    }
}

// ============================================================================
// RFC 9114: HTTP/3 Frame Codec & Settings
// ============================================================================

/// HTTP/3 Application Error Codes (RFC 9114 §8.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum H3ErrorCode {
    NoError,
    GeneralProtocolError,
    InternalError,
    StreamCreationError,
    ClosedCriticalStream,
    FrameUnexpected,
    FrameError,
    ExcessiveLoad,
    IdError,
    SettingsError,
    MissingSettings,
    RequestRejected,
    RequestCancelled,
    RequestIncomplete,
    MessageError,
    ConnectError,
    VersionFallback,
    Unknown(u64),
}

impl H3ErrorCode {
    pub fn to_u64(self) -> u64 {
        match self {
            Self::NoError => 0x0100,
            Self::GeneralProtocolError => 0x0101,
            Self::InternalError => 0x0102,
            Self::StreamCreationError => 0x0103,
            Self::ClosedCriticalStream => 0x0104,
            Self::FrameUnexpected => 0x0105,
            Self::FrameError => 0x0106,
            Self::ExcessiveLoad => 0x0107,
            Self::IdError => 0x0108,
            Self::SettingsError => 0x0109,
            Self::MissingSettings => 0x010a,
            Self::RequestRejected => 0x010b,
            Self::RequestCancelled => 0x010c,
            Self::RequestIncomplete => 0x010d,
            Self::MessageError => 0x010e,
            Self::ConnectError => 0x010f,
            Self::VersionFallback => 0x0110,
            Self::Unknown(v) => v,
        }
    }

    pub fn from_u64(v: u64) -> Self {
        match v {
            0x0100 => Self::NoError,
            0x0101 => Self::GeneralProtocolError,
            0x0102 => Self::InternalError,
            0x0103 => Self::StreamCreationError,
            0x0104 => Self::ClosedCriticalStream,
            0x0105 => Self::FrameUnexpected,
            0x0106 => Self::FrameError,
            0x0107 => Self::ExcessiveLoad,
            0x0108 => Self::IdError,
            0x0109 => Self::SettingsError,
            0x010a => Self::MissingSettings,
            0x010b => Self::RequestRejected,
            0x010c => Self::RequestCancelled,
            0x010d => Self::RequestIncomplete,
            0x010e => Self::MessageError,
            0x010f => Self::ConnectError,
            0x0110 => Self::VersionFallback,
            other => Self::Unknown(other),
        }
    }
}

/// HTTP/3 unidirectional stream type identifiers (RFC 9114 §6.2 & RFC 9204 §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum H3UniStreamType {
    Control,
    Push,
    QpackEncoder,
    QpackDecoder,
    Unknown(u64),
}

impl H3UniStreamType {
    pub fn to_u64(self) -> u64 {
        match self {
            Self::Control => 0x00,
            Self::Push => 0x01,
            Self::QpackEncoder => 0x02,
            Self::QpackDecoder => 0x03,
            Self::Unknown(v) => v,
        }
    }

    pub fn from_u64(v: u64) -> Self {
        match v {
            0x00 => Self::Control,
            0x01 => Self::Push,
            0x02 => Self::QpackEncoder,
            0x03 => Self::QpackDecoder,
            other => Self::Unknown(other),
        }
    }
}

/// HTTP/3 SETTINGS frame parameters (RFC 9114 §7.2.4.1 & RFC 9204 §5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct H3Settings {
    pub qpack_max_table_capacity: Option<u64>,
    pub max_field_section_size: Option<u64>,
    pub qpack_blocked_streams: Option<u64>,
    pub enable_connect_protocol: Option<bool>,
    pub h3_datagram: Option<bool>,
    pub unknown: Vec<(u64, u64)>,
}

impl H3Settings {
    pub const ID_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
    pub const ID_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
    pub const ID_QPACK_BLOCKED_STREAMS: u64 = 0x07;
    pub const ID_ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
    pub const ID_H3_DATAGRAM: u64 = 0x33;

    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), QuicH3Error> {
        if let Some(v) = self.qpack_max_table_capacity {
            encode_varint(Self::ID_QPACK_MAX_TABLE_CAPACITY, out)?;
            encode_varint(v, out)?;
        }
        if let Some(v) = self.max_field_section_size {
            encode_varint(Self::ID_MAX_FIELD_SECTION_SIZE, out)?;
            encode_varint(v, out)?;
        }
        if let Some(v) = self.qpack_blocked_streams {
            encode_varint(Self::ID_QPACK_BLOCKED_STREAMS, out)?;
            encode_varint(v, out)?;
        }
        if let Some(v) = self.enable_connect_protocol {
            encode_varint(Self::ID_ENABLE_CONNECT_PROTOCOL, out)?;
            encode_varint(u64::from(v), out)?;
        }
        if let Some(v) = self.h3_datagram {
            encode_varint(Self::ID_H3_DATAGRAM, out)?;
            encode_varint(u64::from(v), out)?;
        }
        for &(k, v) in &self.unknown {
            encode_varint(k, out)?;
            encode_varint(v, out)?;
        }
        Ok(())
    }

    pub fn decode(buf: &[u8]) -> Result<Self, QuicH3Error> {
        let mut c = Cursor::new(buf);
        let mut s = Self::default();
        let mut seen = HashSet::new();

        while c.remaining() > 0 {
            let id = c.read_varint()?;
            let val = c.read_varint()?;

            // RFC 9114 §7.2.4.1: Reserved HTTP/2 settings MUST be rejected with H3_SETTINGS_ERROR.
            if matches!(id, 0x02 | 0x03 | 0x04 | 0x05) {
                return Err(QuicH3Error::H3Error(
                    H3ErrorCode::SettingsError,
                    format!("forbidden HTTP/2 setting 0x{id:x} in HTTP/3 SETTINGS"),
                ));
            }
            if !seen.insert(id) {
                return Err(QuicH3Error::H3Error(
                    H3ErrorCode::SettingsError,
                    format!("duplicate HTTP/3 setting 0x{id:x}"),
                ));
            }

            match id {
                Self::ID_QPACK_MAX_TABLE_CAPACITY => s.qpack_max_table_capacity = Some(val),
                Self::ID_MAX_FIELD_SECTION_SIZE => s.max_field_section_size = Some(val),
                Self::ID_QPACK_BLOCKED_STREAMS => s.qpack_blocked_streams = Some(val),
                Self::ID_ENABLE_CONNECT_PROTOCOL => {
                    if val > 1 {
                        return Err(QuicH3Error::H3Error(
                            H3ErrorCode::SettingsError,
                            "ENABLE_CONNECT_PROTOCOL must be 0 or 1".into(),
                        ));
                    }
                    s.enable_connect_protocol = Some(val == 1);
                }
                Self::ID_H3_DATAGRAM => {
                    if val > 1 {
                        return Err(QuicH3Error::H3Error(
                            H3ErrorCode::SettingsError,
                            "H3_DATAGRAM must be 0 or 1".into(),
                        ));
                    }
                    s.h3_datagram = Some(val == 1);
                }
                other => s.unknown.push((other, val)),
            }
        }
        Ok(s)
    }
}

/// HTTP/3 Frame (RFC 9114 §7.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum H3Frame {
    Data(Vec<u8>),
    Headers(Vec<u8>),
    CancelPush(u64),
    Settings(H3Settings),
    PushPromise {
        push_id: u64,
        encoded_field_section: Vec<u8>,
    },
    Goaway(u64),
    MaxPushId(u64),
    Unknown {
        frame_type: u64,
        payload: Vec<u8>,
    },
}

impl H3Frame {
    pub const TYPE_DATA: u64 = 0x00;
    pub const TYPE_HEADERS: u64 = 0x01;
    pub const TYPE_CANCEL_PUSH: u64 = 0x03;
    pub const TYPE_SETTINGS: u64 = 0x04;
    pub const TYPE_PUSH_PROMISE: u64 = 0x05;
    pub const TYPE_GOAWAY: u64 = 0x07;
    pub const TYPE_MAX_PUSH_ID: u64 = 0x0D;

    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), QuicH3Error> {
        let mut payload = Vec::new();
        let ftype = match self {
            Self::Data(b) => {
                payload.extend_from_slice(b);
                Self::TYPE_DATA
            }
            Self::Headers(b) => {
                payload.extend_from_slice(b);
                Self::TYPE_HEADERS
            }
            Self::CancelPush(id) => {
                encode_varint(*id, &mut payload)?;
                Self::TYPE_CANCEL_PUSH
            }
            Self::Settings(s) => {
                s.encode(&mut payload)?;
                Self::TYPE_SETTINGS
            }
            Self::PushPromise {
                push_id,
                encoded_field_section,
            } => {
                encode_varint(*push_id, &mut payload)?;
                payload.extend_from_slice(encoded_field_section);
                Self::TYPE_PUSH_PROMISE
            }
            Self::Goaway(id) => {
                encode_varint(*id, &mut payload)?;
                Self::TYPE_GOAWAY
            }
            Self::MaxPushId(id) => {
                encode_varint(*id, &mut payload)?;
                Self::TYPE_MAX_PUSH_ID
            }
            Self::Unknown {
                frame_type,
                payload: p,
            } => {
                payload.extend_from_slice(p);
                *frame_type
            }
        };

        encode_varint(ftype, out)?;
        encode_varint(payload.len() as u64, out)?;
        out.extend_from_slice(&payload);
        Ok(())
    }

    pub fn decode(buf: &[u8]) -> Result<(Self, usize), QuicH3Error> {
        let mut c = Cursor::new(buf);
        let ftype = c.read_varint()?;
        let len = c.read_varint()? as usize;
        let payload = c.read_bytes(len)?;

        // RFC 9114 §7.2.8: Reserved HTTP/2 frame types MUST trigger H3_FRAME_UNEXPECTED.
        if matches!(ftype, 0x02 | 0x06 | 0x08 | 0x09) {
            return Err(QuicH3Error::H3Error(
                H3ErrorCode::FrameUnexpected,
                format!("forbidden HTTP/2 frame type 0x{ftype:x} in HTTP/3"),
            ));
        }

        let frame = match ftype {
            Self::TYPE_DATA => Self::Data(payload.to_vec()),
            Self::TYPE_HEADERS => Self::Headers(payload.to_vec()),
            Self::TYPE_CANCEL_PUSH => {
                let (id, used) = decode_varint(payload)?;
                if used != payload.len() {
                    return Err(QuicH3Error::H3Error(
                        H3ErrorCode::FrameError,
                        "trailing bytes in CANCEL_PUSH".into(),
                    ));
                }
                Self::CancelPush(id)
            }
            Self::TYPE_SETTINGS => Self::Settings(H3Settings::decode(payload)?),
            Self::TYPE_PUSH_PROMISE => {
                let (push_id, used) = decode_varint(payload)?;
                Self::PushPromise {
                    push_id,
                    encoded_field_section: payload[used..].to_vec(),
                }
            }
            Self::TYPE_GOAWAY => {
                let (id, used) = decode_varint(payload)?;
                if used != payload.len() {
                    return Err(QuicH3Error::H3Error(
                        H3ErrorCode::FrameError,
                        "trailing bytes in GOAWAY".into(),
                    ));
                }
                Self::Goaway(id)
            }
            Self::TYPE_MAX_PUSH_ID => {
                let (id, used) = decode_varint(payload)?;
                if used != payload.len() {
                    return Err(QuicH3Error::H3Error(
                        H3ErrorCode::FrameError,
                        "trailing bytes in MAX_PUSH_ID".into(),
                    ));
                }
                Self::MaxPushId(id)
            }
            other => Self::Unknown {
                frame_type: other,
                payload: payload.to_vec(),
            },
        };
        Ok((frame, c.pos))
    }
}

// ============================================================================
// RFC 9204: QPACK 99-Entry Static Table, Dynamic Table & Field Section Codec
// ============================================================================

/// Complete 99-entry QPACK Static Table (RFC 9204 Appendix A, indices 0..=98).
pub const QPACK_STATIC_TABLE: [(&str, &str); 99] = [
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains; preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

/// Encode a prefix integer per RFC 7541 §5.1 / RFC 9204 §4.1.1.
pub fn encode_prefix_int(value: u64, prefix_bits: u8, first_byte_mask: u8, out: &mut Vec<u8>) {
    let max_prefix = (1u64 << prefix_bits) - 1;
    if value < max_prefix {
        out.push(first_byte_mask | (value as u8));
    } else {
        out.push(first_byte_mask | (max_prefix as u8));
        let mut rem = value - max_prefix;
        while rem >= 128 {
            out.push(((rem & 0x7F) as u8) | 0x80);
            rem >>= 7;
        }
        out.push(rem as u8);
    }
}

/// Decode a prefix integer per RFC 7541 §5.1 / RFC 9204 §4.1.1.
pub fn decode_prefix_int(buf: &[u8], prefix_bits: u8) -> Result<(u64, usize), QuicH3Error> {
    if buf.is_empty() {
        return Err(QuicH3Error::UnexpectedEof);
    }
    let max_prefix = (1u64 << prefix_bits) - 1;
    let first = u64::from(buf[0]) & max_prefix;
    if first < max_prefix {
        return Ok((first, 1));
    }
    let mut val = max_prefix;
    let mut shift = 0u32;
    let mut pos = 1usize;
    loop {
        if pos >= buf.len() {
            return Err(QuicH3Error::UnexpectedEof);
        }
        let b = buf[pos];
        pos += 1;
        if shift >= 63 {
            return Err(QuicH3Error::QpackError("prefix integer overflow".into()));
        }
        val = val
            .checked_add(u64::from(b & 0x7F) << shift)
            .ok_or_else(|| QuicH3Error::QpackError("prefix integer overflow".into()))?;
        if (b & 0x80) == 0 {
            return Ok((val, pos));
        }
        shift += 7;
    }
}

/// A single QPACK dynamic table entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QpackEntry {
    pub name: String,
    pub value: String,
    pub abs_index: u64,
}

impl QpackEntry {
    /// Entry size per RFC 9204 §3.2.1: `name.len() + value.len() + 32`.
    pub fn size(&self) -> usize {
        self.name.len() + self.value.len() + 32
    }
}

/// QPACK Dynamic Table (RFC 9204 §3.2).
#[derive(Debug, Clone)]
pub struct QpackDynamicTable {
    entries: VecDeque<QpackEntry>,
    current_size: usize,
    capacity: usize,
    inserted_count: u64,
}

impl QpackDynamicTable {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            current_size: 0,
            capacity,
            inserted_count: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn current_size(&self) -> usize {
        self.current_size
    }

    pub fn inserted_count(&self) -> u64 {
        self.inserted_count
    }

    pub fn set_capacity(&mut self, new_capacity: usize) {
        self.capacity = new_capacity;
        while self.current_size > self.capacity {
            if let Some(evicted) = self.entries.pop_front() {
                self.current_size -= evicted.size();
            } else {
                break;
            }
        }
    }

    /// Insert `(name, value)` into the dynamic table, evicting oldest entries as needed.
    /// Returns the assigned absolute index if it fits in capacity.
    pub fn insert(&mut self, name: String, value: String) -> Result<u64, QuicH3Error> {
        let entry_size = name.len() + value.len() + 32;
        if entry_size > self.capacity {
            return Err(QuicH3Error::QpackError(format!(
                "entry size {entry_size} exceeds dynamic table capacity {}",
                self.capacity
            )));
        }
        while self.current_size + entry_size > self.capacity {
            if let Some(evicted) = self.entries.pop_front() {
                self.current_size -= evicted.size();
            } else {
                break;
            }
        }
        let abs_index = self.inserted_count;
        self.inserted_count += 1;
        self.current_size += entry_size;
        self.entries.push_back(QpackEntry {
            name,
            value,
            abs_index,
        });
        Ok(abs_index)
    }

    /// Look up by absolute index.
    pub fn get_abs(&self, abs_index: u64) -> Option<&QpackEntry> {
        let first = self.entries.front()?.abs_index;
        if abs_index < first {
            return None;
        }
        let offset = (abs_index - first) as usize;
        self.entries.get(offset)
    }

    /// Find an exact `(name, value)` or name-only match in the dynamic table.
    pub fn find(&self, name: &str, value: &str) -> (Option<u64>, Option<u64>) {
        let mut name_match = None;
        for e in self.entries.iter().rev() {
            if e.name == name {
                if e.value == value {
                    return (Some(e.abs_index), Some(e.abs_index));
                }
                if name_match.is_none() {
                    name_match = Some(e.abs_index);
                }
            }
        }
        (None, name_match)
    }
}

/// QPACK Encoder/Decoder pair (RFC 9204 §4.5).
#[derive(Debug, Clone)]
pub struct QpackCodec {
    pub dynamic_table: QpackDynamicTable,
}

impl QpackCodec {
    pub fn new(dynamic_capacity: usize) -> Self {
        Self {
            dynamic_table: QpackDynamicTable::new(dynamic_capacity),
        }
    }

    /// Look up `(name, value)` in the 99-entry QPACK static table.
    /// Returns `(exact_match_idx, name_only_idx)`.
    pub fn find_static(name: &str, value: &str) -> (Option<usize>, Option<usize>) {
        let mut name_idx = None;
        for (i, &(sn, sv)) in QPACK_STATIC_TABLE.iter().enumerate() {
            if sn == name {
                if sv == value {
                    return (Some(i), Some(i));
                }
                if name_idx.is_none() {
                    name_idx = Some(i);
                }
            }
        }
        (None, name_idx)
    }

    /// Encode a header list into a QPACK Encoded Field Section (RFC 9204 §4.5).
    /// Uses static table indexing and dynamic table indexing (when `use_dynamic` is true and
    /// entries are already present in `dynamic_table`), with zero-blocked-stream safety when
    /// `dynamic_table` is empty.
    pub fn encode_field_section(
        &self,
        headers: &[(String, String)],
        use_dynamic: bool,
    ) -> Result<Vec<u8>, QuicH3Error> {
        let mut body = Vec::new();
        let mut max_abs_referenced: Option<u64> = None;
        let base = self.dynamic_table.inserted_count();

        for (raw_name, value) in headers {
            let name = raw_name.to_ascii_lowercase();
            let (static_exact, static_name) = Self::find_static(&name, value);

            if let Some(idx) = static_exact {
                // Indexed Field Line, Static (1 T=1 Index[6+])
                encode_prefix_int(idx as u64, 6, 0xC0, &mut body);
                continue;
            }

            if use_dynamic && base > 0 {
                let (dyn_exact, dyn_name) = self.dynamic_table.find(&name, value);
                if let Some(abs) = dyn_exact {
                    if abs < base {
                        let rel = base - 1 - abs;
                        encode_prefix_int(rel, 6, 0x80, &mut body);
                        max_abs_referenced =
                            Some(max_abs_referenced.map_or(abs, |m| m.max(abs)));
                        continue;
                    }
                }
                if let Some(abs) = dyn_name {
                    if abs < base && static_name.is_none() {
                        let rel = base - 1 - abs;
                        // Literal Field Line With Name Reference, Dynamic (01 N=0 T=0 NameIdx[4+])
                        encode_prefix_int(rel, 4, 0x40, &mut body);
                        encode_qpack_string(value.as_bytes(), &mut body);
                        max_abs_referenced =
                            Some(max_abs_referenced.map_or(abs, |m| m.max(abs)));
                        continue;
                    }
                }
            }

            if let Some(idx) = static_name {
                // Literal Field Line With Name Reference, Static (01 N=0 T=1 NameIdx[4+])
                encode_prefix_int(idx as u64, 4, 0x50, &mut body);
                encode_qpack_string(value.as_bytes(), &mut body);
            } else {
                // Literal Field Line With Literal Name (001 N=0 H=0 NameLen[3+])
                encode_prefix_int(name.len() as u64, 3, 0x20, &mut body);
                body.extend_from_slice(name.as_bytes());
                encode_qpack_string(value.as_bytes(), &mut body);
            }
        }

        // Field Section Prefix (RFC 9204 §4.5.1):
        // Required Insert Count (8-bit prefix) + Sign (1 bit) + Delta Base (7-bit prefix).
        let mut out = Vec::with_capacity(body.len() + 4);
        let ric = max_abs_referenced.map_or(0, |m| m + 1);
        if ric == 0 {
            out.push(0x00); // Encoded Required Insert Count = 0
            out.push(0x00); // S=0, Delta Base = 0
        } else {
            let max_entries = (self.dynamic_table.capacity() / 32) as u64;
            if max_entries == 0 {
                return Err(QuicH3Error::QpackError(
                    "dynamic table reference with zero capacity".into(),
                ));
            }
            let encoded_ric = (ric % (2 * max_entries)) + 1;
            encode_prefix_int(encoded_ric, 8, 0x00, &mut out);
            if base >= ric {
                encode_prefix_int(base - ric, 7, 0x00, &mut out);
            } else {
                encode_prefix_int(ric - base - 1, 7, 0x80, &mut out);
            }
        }
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decode a QPACK Encoded Field Section (RFC 9204 §4.5) into `(name, value)` pairs.
    pub fn decode_field_section(&self, buf: &[u8]) -> Result<Vec<(String, String)>, QuicH3Error> {
        let mut pos = 0usize;

        // 1. Decode Required Insert Count (RFC 9204 §4.5.1.1)
        let (encoded_ric, n1) = decode_prefix_int(&buf[pos..], 8)?;
        pos += n1;
        let ric = if encoded_ric == 0 {
            0u64
        } else {
            let max_entries = (self.dynamic_table.capacity() / 32) as u64;
            if max_entries == 0 {
                return Err(QuicH3Error::QpackError(
                    "non-zero Required Insert Count with zero table capacity".into(),
                ));
            }
            let full_range = 2 * max_entries;
            if encoded_ric > full_range {
                return Err(QuicH3Error::QpackError("invalid encoded RIC".into()));
            }
            let total = self.dynamic_table.inserted_count();
            let max_value = total + max_entries;
            let max_wrapped = (max_value / full_range) * full_range;
            let mut req = max_wrapped + encoded_ric - 1;
            if req > max_value {
                if req <= full_range {
                    return Err(QuicH3Error::QpackError("RIC wrap-around error".into()));
                }
                req -= full_range;
            }
            if req == 0 {
                return Err(QuicH3Error::QpackError("decoded RIC is 0".into()));
            }
            req
        };

        // 2. Decode Sign & Delta Base (RFC 9204 §4.5.1.2)
        if pos >= buf.len() {
            return Err(QuicH3Error::UnexpectedEof);
        }
        let sign = (buf[pos] & 0x80) != 0;
        let (delta_base, n2) = decode_prefix_int(&buf[pos..], 7)?;
        pos += n2;
        let base = if !sign {
            ric + delta_base
        } else {
            ric.checked_sub(delta_base + 1)
                .ok_or_else(|| QuicH3Error::QpackError("negative QPACK base".into()))?
        };

        // 3. Decode Field Line Representations
        let mut headers = Vec::new();
        while pos < buf.len() {
            let b = buf[pos];
            if (b & 0x80) != 0 {
                // Indexed Field Line (1 T Index[6+])
                let is_static = (b & 0x40) != 0;
                let (idx, used) = decode_prefix_int(&buf[pos..], 6)?;
                pos += used;
                if is_static {
                    let &(n, v) = QPACK_STATIC_TABLE
                        .get(idx as usize)
                        .ok_or_else(|| QuicH3Error::QpackError(format!("static idx {idx} OOB")))?;
                    headers.push((n.to_string(), v.to_string()));
                } else {
                    let abs = base
                        .checked_sub(idx + 1)
                        .ok_or_else(|| QuicH3Error::QpackError("dynamic relative idx OOB".into()))?;
                    let e = self
                        .dynamic_table
                        .get_abs(abs)
                        .ok_or_else(|| QuicH3Error::QpackError(format!("dynamic abs {abs} missing")))?;
                    headers.push((e.name.clone(), e.value.clone()));
                }
            } else if (b & 0x40) != 0 {
                // Literal Field Line With Name Reference (01 N T NameIdx[4+])
                let is_static = (b & 0x10) != 0;
                let (idx, used) = decode_prefix_int(&buf[pos..], 4)?;
                pos += used;
                let name = if is_static {
                    QPACK_STATIC_TABLE
                        .get(idx as usize)
                        .ok_or_else(|| QuicH3Error::QpackError(format!("static idx {idx} OOB")))?
                        .0
                        .to_string()
                } else {
                    let abs = base
                        .checked_sub(idx + 1)
                        .ok_or_else(|| QuicH3Error::QpackError("dynamic relative idx OOB".into()))?;
                    self.dynamic_table
                        .get_abs(abs)
                        .ok_or_else(|| QuicH3Error::QpackError(format!("dynamic abs {abs} missing")))?
                        .name
                        .clone()
                };
                let (val_bytes, vused) = decode_qpack_string(&buf[pos..])?;
                pos += vused;
                let val = String::from_utf8_lossy(&val_bytes).into_owned();
                headers.push((name, val));
            } else if (b & 0x20) != 0 {
                // Literal Field Line With Literal Name (001 N H NameLen[3+])
                let huffman_name = (b & 0x08) != 0;
                let (nlen, nused) = decode_prefix_int(&buf[pos..], 3)?;
                pos += nused;
                if pos + (nlen as usize) > buf.len() {
                    return Err(QuicH3Error::UnexpectedEof);
                }
                let raw_name = &buf[pos..pos + (nlen as usize)];
                pos += nlen as usize;
                let name_bytes = if huffman_name {
                    return Err(QuicH3Error::QpackError(
                        "huffman literal name decoding requires hpack decoder".into(),
                    ));
                } else {
                    raw_name.to_vec()
                };
                let (val_bytes, vused) = decode_qpack_string(&buf[pos..])?;
                pos += vused;
                headers.push((
                    String::from_utf8_lossy(&name_bytes).into_owned(),
                    String::from_utf8_lossy(&val_bytes).into_owned(),
                ));
            } else if (b & 0x10) != 0 {
                // Indexed Field Line With Post-Base Index (0001 Index[4+])
                let (idx, used) = decode_prefix_int(&buf[pos..], 4)?;
                pos += used;
                let abs = base + idx;
                let e = self
                    .dynamic_table
                    .get_abs(abs)
                    .ok_or_else(|| QuicH3Error::QpackError(format!("post-base abs {abs} missing")))?;
                headers.push((e.name.clone(), e.value.clone()));
            } else {
                // Literal Field Line With Post-Base Name Reference (0000 N NameIdx[3+])
                let (idx, used) = decode_prefix_int(&buf[pos..], 3)?;
                pos += used;
                let abs = base + idx;
                let name = self
                    .dynamic_table
                    .get_abs(abs)
                    .ok_or_else(|| QuicH3Error::QpackError(format!("post-base abs {abs} missing")))?
                    .name
                    .clone();
                let (val_bytes, vused) = decode_qpack_string(&buf[pos..])?;
                pos += vused;
                headers.push((name, String::from_utf8_lossy(&val_bytes).into_owned()));
            }
        }

        Ok(headers)
    }
}

fn encode_qpack_string(bytes: &[u8], out: &mut Vec<u8>) {
    encode_prefix_int(bytes.len() as u64, 7, 0x00, out);
    out.extend_from_slice(bytes);
}

fn decode_qpack_string(buf: &[u8]) -> Result<(Vec<u8>, usize), QuicH3Error> {
    if buf.is_empty() {
        return Err(QuicH3Error::UnexpectedEof);
    }
    let huffman = (buf[0] & 0x80) != 0;
    let (len, used) = decode_prefix_int(buf, 7)?;
    let len = len as usize;
    if used + len > buf.len() {
        return Err(QuicH3Error::UnexpectedEof);
    }
    let slice = &buf[used..used + len];
    if huffman {
        return Err(QuicH3Error::QpackError(
            "huffman string decoding not enabled in raw QPACK literal".into(),
        ));
    }
    Ok((slice.to_vec(), used + len))
}

// ============================================================================
// HTTP/2 & HTTP/3 Origin Connection Coalescer (RFC 9113 §9.1.1 / RFC 9114 §3.3)
// ============================================================================

/// Origin tuple `(scheme, host, port)` for connection coalescing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CoalesceOrigin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl CoalesceOrigin {
    pub fn new(scheme: &str, host: &str, port: u16) -> Self {
        Self {
            scheme: scheme.to_ascii_lowercase(),
            host: host.trim_end_matches('.').to_ascii_lowercase(),
            port,
        }
    }
}

/// TLS certificate Subject Alternative Name entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsSan {
    DnsName(String),
    IpAddress(IpAddr),
}

/// Check if a hostname matches a single TLS DNS SAN (exact or RFC 6125 single-label wildcard `*.example.com`).
pub fn tls_san_matches_host(san: &TlsSan, host: &str) -> bool {
    let norm_host = host.trim_end_matches('.').to_ascii_lowercase();
    match san {
        TlsSan::DnsName(pattern) => {
            let norm_pat = pattern.trim_end_matches('.').to_ascii_lowercase();
            if norm_pat == norm_host {
                return true;
            }
            if let Some(suffix) = norm_pat.strip_prefix("*.") {
                // Must have at least two labels in the wildcard suffix (e.g. `*.example.com`, never `*.com`).
                if !suffix.contains('.') {
                    return false;
                }
                // Single-label left-most wildcard match: `a.example.com` matches `*.example.com`,
                // but `a.b.example.com` and `example.com` do NOT match.
                if let Some(prefix) = norm_host.strip_suffix(suffix) {
                    if let Some(label) = prefix.strip_suffix('.') {
                        return !label.is_empty() && !label.contains('.');
                    }
                }
            }
            false
        }
        TlsSan::IpAddress(ip) => norm_host.parse::<IpAddr>().map_or(false, |h_ip| h_ip == *ip),
    }
}

/// Metadata for an active HTTP/2 or HTTP/3 connection eligible for origin coalescing.
#[derive(Debug, Clone)]
pub struct ActiveConnection {
    pub connection_id: u64,
    pub scheme: String,
    pub port: u16,
    pub remote_ip: IpAddr,
    pub resolved_ips: HashSet<IpAddr>,
    pub cert_sans: Vec<TlsSan>,
    pub uses_client_cert: bool,
    pub is_h3: bool,
}

/// HTTP/2 & HTTP/3 Origin Connection Coalescer (RFC 9113 §9.1.1 / RFC 9114 §3.3).
///
/// Coalesces requests for a new origin onto an existing connection when:
/// 1. Scheme and port match (`https` + same port).
/// 2. Neither connection uses client-certificate authentication.
/// 3. DNS IP sets overlap (the target origin resolves to at least one IP shared with the connection's DNS set or remote IP).
/// 4. The existing connection's TLS certificate SANs cover the target origin's hostname (exact or single-label wildcard).
/// 5. The connection has not previously returned `421 Misdirected Request` for this origin.
#[derive(Debug, Default)]
pub struct ConnectionCoalescer {
    connections: HashMap<u64, ActiveConnection>,
    /// `(connection_id, origin)` pairs permanently excluded due to `421 Misdirected Request`.
    misdirected: HashSet<(u64, CoalesceOrigin)>,
}

impl ConnectionCoalescer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_connection(&mut self, conn: ActiveConnection) {
        self.connections.insert(conn.connection_id, conn);
    }

    pub fn remove_connection(&mut self, connection_id: u64) {
        self.connections.remove(&connection_id);
        self.misdirected.retain(|(cid, _)| *cid != connection_id);
    }

    /// Record a `421 Misdirected Request` response so future requests for `origin` never reuse `connection_id`.
    pub fn mark_misdirected(&mut self, connection_id: u64, origin: CoalesceOrigin) {
        self.misdirected.insert((connection_id, origin));
    }

    /// Check whether a specific connection can coalesce `target_origin` given its resolved `target_ips`.
    pub fn can_coalesce(
        &self,
        conn: &ActiveConnection,
        target_origin: &CoalesceOrigin,
        target_ips: &HashSet<IpAddr>,
    ) -> bool {
        // Only HTTPS origins can be coalesced safely (requires TLS cert authority).
        if conn.scheme != "https" || target_origin.scheme != "https" {
            return false;
        }
        if conn.port != target_origin.port {
            return false;
        }
        if conn.uses_client_cert {
            return false;
        }
        if self
            .misdirected
            .contains(&(conn.connection_id, target_origin.clone()))
        {
            return false;
        }

        // DNS IP overlap check: target_ips must contain conn.remote_ip or intersect conn.resolved_ips.
        let ip_overlap = target_ips.contains(&conn.remote_ip)
            || target_ips.iter().any(|ip| conn.resolved_ips.contains(ip));
        if !ip_overlap {
            return false;
        }

        // TLS SAN authoritative check.
        conn.cert_sans
            .iter()
            .any(|san| tls_san_matches_host(san, &target_origin.host))
    }

    /// Find an existing active connection that can coalesce `target_origin`.
    /// Prefers HTTP/3 connections over HTTP/2 connections when multiple match.
    pub fn find_coalescable(
        &self,
        target_origin: &CoalesceOrigin,
        target_ips: &HashSet<IpAddr>,
    ) -> Option<u64> {
        let mut best: Option<&ActiveConnection> = None;
        for conn in self.connections.values() {
            if self.can_coalesce(conn, target_origin, target_ips) {
                match best {
                    None => best = Some(conn),
                    Some(prev) => {
                        if conn.is_h3 && !prev.is_h3 {
                            best = Some(conn);
                        } else if conn.is_h3 == prev.is_h3
                            && conn.connection_id < prev.connection_id
                        {
                            best = Some(conn);
                        }
                    }
                }
            }
        }
        best.map(|c| c.connection_id)
    }
}
