//! Strict WebAssembly binary cursor and LEB128 decoders/encoders (Core Spec §5.2).

use crate::error::DecodeError;

/// Bounds-checked binary cursor over a WebAssembly byte slice.
pub struct BinaryReader<'a> {
    data: &'a [u8],
    pos: usize,
    base_offset: usize,
}

impl<'a> BinaryReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, base_offset: 0 }
    }

    pub fn sub_reader(&mut self, len: usize) -> Result<BinaryReader<'a>, DecodeError> {
        let start = self.pos;
        let end = start
            .checked_add(len)
            .ok_or_else(|| self.err("section length overflow"))?;
        if end > self.data.len() {
            return Err(self.err("unexpected end of section"));
        }
        self.pos = end;
        Ok(BinaryReader {
            data: &self.data[start..end],
            pos: 0,
            base_offset: self.base_offset + start,
        })
    }

    #[inline]
    pub fn offset(&self) -> usize {
        self.base_offset + self.pos
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    #[inline]
    pub fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    #[inline]
    pub fn err(&self, msg: impl Into<String>) -> DecodeError {
        DecodeError::new(self.offset(), msg)
    }

    #[inline]
    pub fn peek_byte(&self) -> Result<u8, DecodeError> {
        self.data
            .get(self.pos)
            .copied()
            .ok_or_else(|| self.err("unexpected end of input"))
    }

    #[inline]
    pub fn read_byte(&mut self) -> Result<u8, DecodeError> {
        let b = self.peek_byte()?;
        self.pos += 1;
        Ok(b)
    }

    pub fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| self.err("byte slice length overflow"))?;
        if end > self.data.len() {
            return Err(self.err("unexpected end of input"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub fn read_f32(&mut self) -> Result<f32, DecodeError> {
        let bytes = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn read_f64(&mut self) -> Result<f64, DecodeError> {
        let bytes = self.read_bytes(8)?;
        Ok(f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    /// Reads an unsigned 32-bit LEB128 integer, rejecting encodings longer than 5 bytes
    /// or with non-zero unused upper bits in the 5th byte (Core Spec §5.2.2).
    pub fn read_u32(&mut self) -> Result<u32, DecodeError> {
        let start = self.offset();
        let mut result = 0u32;
        let mut shift = 0u32;
        for byte_idx in 0..5 {
            let byte = self.read_byte()?;
            let low = (byte & 0x7F) as u32;
            if byte_idx == 4 && (byte & 0xF0) != 0 {
                return Err(DecodeError::new(start, "integer representation too long (u32)"));
            }
            result |= low << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err(DecodeError::new(start, "integer representation too long (u32)"))
    }

    /// Reads a signed 32-bit LEB128 integer with strict sign-bit validation.
    pub fn read_i32(&mut self) -> Result<i32, DecodeError> {
        let start = self.offset();
        let mut result = 0i32;
        let mut shift = 0u32;
        for byte_idx in 0..5 {
            let byte = self.read_byte()?;
            if byte_idx == 4 {
                if (byte & 0x80) != 0 {
                    return Err(DecodeError::new(start, "integer representation too long (i32)"));
                }
                let sign_bit = (byte & 0x08) != 0;
                let upper = byte & 0x70;
                if (sign_bit && upper != 0x70) || (!sign_bit && upper != 0x00) {
                    return Err(DecodeError::new(start, "integer too large (i32)"));
                }
            }
            result |= ((byte & 0x7F) as i32).wrapping_shl(shift);
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 32 && (byte & 0x40) != 0 {
                    result |= !0i32 << shift;
                }
                return Ok(result);
            }
        }
        Err(DecodeError::new(start, "integer representation too long (i32)"))
    }

    /// Reads a signed 33-bit LEB128 integer (used for `blocktype` type indices).
    pub fn read_i33(&mut self) -> Result<i64, DecodeError> {
        let start = self.offset();
        let mut result = 0i64;
        let mut shift = 0u32;
        for byte_idx in 0..5 {
            let byte = self.read_byte()?;
            if byte_idx == 4 {
                if (byte & 0x80) != 0 {
                    return Err(DecodeError::new(start, "integer representation too long (i33)"));
                }
                let sign_bit = (byte & 0x10) != 0;
                let upper = byte & 0x60;
                if (sign_bit && upper != 0x60) || (!sign_bit && upper != 0x00) {
                    return Err(DecodeError::new(start, "integer too large (i33)"));
                }
            }
            result |= ((byte & 0x7F) as i64) << shift;
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 64 && (byte & 0x40) != 0 {
                    result |= !0i64 << shift;
                }
                return Ok(result);
            }
        }
        Err(DecodeError::new(start, "integer representation too long (i33)"))
    }

    /// Reads a signed 64-bit LEB128 integer with strict 10th-byte sign check.
    pub fn read_i64(&mut self) -> Result<i64, DecodeError> {
        let start = self.offset();
        let mut result = 0i64;
        let mut shift = 0u32;
        for byte_idx in 0..10 {
            let byte = self.read_byte()?;
            if byte_idx == 9 {
                if (byte & 0x80) != 0 {
                    return Err(DecodeError::new(start, "integer representation too long (i64)"));
                }
                let sign_bit = (byte & 0x01) != 0;
                let upper = byte & 0x7E;
                if (sign_bit && upper != 0x7E) || (!sign_bit && upper != 0x00) {
                    return Err(DecodeError::new(start, "integer too large (i64)"));
                }
            }
            result |= ((byte & 0x7F) as i64).wrapping_shl(shift);
            shift += 7;
            if (byte & 0x80) == 0 {
                if shift < 64 && (byte & 0x40) != 0 {
                    result |= !0i64 << shift;
                }
                return Ok(result);
            }
        }
        Err(DecodeError::new(start, "integer representation too long (i64)"))
    }

    /// Reads a length-prefixed UTF-8 string (`name` in Core Spec §5.2.4).
    pub fn read_name(&mut self) -> Result<String, DecodeError> {
        let start = self.offset();
        let len = self.read_u32()? as usize;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(ToOwned::to_owned)
            .map_err(|_| DecodeError::new(start, "malformed UTF-8 encoding in name"))
    }
}

/// Encodes an unsigned 32-bit integer as LEB128 (used by the WAT assembler).
pub fn write_u32(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

/// Encodes a signed 32-bit integer as LEB128.
pub fn write_i32(out: &mut Vec<u8>, mut v: i32) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        let done = (v == 0 && (byte & 0x40) == 0) || (v == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

/// Encodes a signed 64-bit integer as LEB128.
pub fn write_i64(out: &mut Vec<u8>, mut v: i64) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        let done = (v == 0 && (byte & 0x40) == 0) || (v == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

/// Encodes a length-prefixed UTF-8 string.
pub fn write_name(out: &mut Vec<u8>, s: &str) {
    write_u32(out, s.len() as u32);
    out.extend_from_slice(s.as_bytes());
}
