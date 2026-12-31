//! Big-endian reads over a table's bytes; every read is bounds-checked.

/// `len` bytes read as unsigned 8-bit values.
pub struct StreamSliceU8<'a>(&'a [u8]);

impl StreamSliceU8<'_> {
    #[inline]
    pub fn get(&self, index: usize) -> Option<u8> {
        self.0.get(index).copied()
    }
}

/// `len` big-endian signed 16-bit values.
pub struct StreamSliceI16<'a>(&'a [u8]);

impl StreamSliceI16<'_> {
    #[inline]
    pub fn get(&self, index: usize) -> Option<i16> {
        let b = self.0.get(index * 2..index * 2 + 2)?;
        Some(i16::from_be_bytes([b[0], b[1]]))
    }
}

/// A read position in a table.
pub struct Stream<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Stream<'a> {
    pub const fn new(bytes: &'a [u8]) -> Stream<'a> {
        Stream { bytes, offset: 0 }
    }

    pub const fn offset(&self) -> usize {
        self.offset
    }

    pub fn seek(&mut self, offset: usize) {
        self.offset = offset;
    }

    pub fn skip(&mut self, n: usize) {
        self.offset = self.offset.saturating_add(n);
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(n)?;
        let s = self.bytes.get(self.offset..end)?;
        self.offset = end;
        Some(s)
    }

    pub fn read_u8_slice(&mut self, len: usize) -> Option<StreamSliceU8<'a>> {
        self.take(len).map(StreamSliceU8)
    }

    pub fn read_i16_slice(&mut self, len: usize) -> Option<StreamSliceI16<'a>> {
        self.take(len.checked_mul(2)?).map(StreamSliceI16)
    }

    pub fn read_u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    pub fn read_u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn read_i16(&mut self) -> Option<i16> {
        self.take(2).map(|b| i16::from_be_bytes([b[0], b[1]]))
    }

    pub fn read_u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_big_endian_and_bounded() {
        let mut s = Stream::new(&[0x01, 0x02, 0xff, 0xfe, 0, 0, 0, 7]);
        assert_eq!(s.read_u16(), Some(0x0102));
        assert_eq!(s.read_i16(), Some(-2));
        assert_eq!(s.read_u32(), Some(7));
        assert_eq!(s.read_u8(), None);
        s.seek(0);
        let v = s.read_i16_slice(2).unwrap();
        assert_eq!((v.get(0), v.get(1), v.get(2)), (Some(0x0102), Some(-2), None));
    }
}
