//! GIF decoder (GIF87a / GIF89a). Decodes the first frame onto the logical screen with its
//! transparency; animation frames after the first are ignored, as for a still image.

use super::{CodecError, Rgba8Image};

/// Whether `bytes` start with a GIF signature.
pub fn is_gif(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, CodecError> {
        let v = *self.b.get(self.pos).ok_or_else(|| CodecError::new("truncated GIF"))?;
        self.pos += 1;
        Ok(v)
    }
    fn u16(&mut self) -> Result<u16, CodecError> {
        Ok(u16::from(self.u8()?) | (u16::from(self.u8()?) << 8))
    }
    fn bytes(&mut self, n: usize) -> Result<&[u8], CodecError> {
        let s = self.b.get(self.pos..self.pos + n).ok_or_else(|| CodecError::new("truncated GIF"))?;
        self.pos += n;
        Ok(s)
    }
    /// Concatenates data sub-blocks up to the zero-length terminator.
    fn sub_blocks(&mut self) -> Result<Vec<u8>, CodecError> {
        let mut out = Vec::new();
        loop {
            let n = self.u8()? as usize;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(self.bytes(n)?);
        }
    }
    /// Like `sub_blocks`, but a truncated stream yields the data that did arrive.
    fn sub_blocks_partial(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(n) = self.u8() {
            if n == 0 {
                break;
            }
            let end = (self.pos + usize::from(n)).min(self.b.len());
            out.extend_from_slice(&self.b[self.pos..end]);
            self.pos = end;
        }
        out
    }
    fn skip_sub_blocks(&mut self) -> Result<(), CodecError> {
        loop {
            let n = self.u8()? as usize;
            if n == 0 {
                return Ok(());
            }
            self.bytes(n)?;
        }
    }
}

fn read_table(r: &mut Reader, size_bits: u8) -> Result<Vec<[u8; 3]>, CodecError> {
    let n = 2usize << size_bits;
    Ok(r.bytes(n * 3)?.as_chunks::<3>().0.to_vec())
}

/// Decodes the first frame of a GIF into RGBA8 at the logical screen size.
pub fn decode(bytes: &[u8], max_pixels: usize) -> Result<Rgba8Image, CodecError> {
    if !is_gif(bytes) {
        return Err(CodecError::new("not a GIF"));
    }
    let mut r = Reader { b: bytes, pos: 6 };
    let sw = r.u16()?;
    let sh = r.u16()?;
    let flags = r.u8()?;
    let _bg = r.u8()?;
    let _aspect = r.u8()?;
    let global = if flags & 0x80 != 0 { Some(read_table(&mut r, flags & 7)?) } else { None };
    let mut transparent: Option<u8> = None;
    loop {
        match r.u8()? {
            0x21 => {
                let label = r.u8()?;
                if label == 0xF9 {
                    let gce = r.sub_blocks()?;
                    if gce.len() >= 4 && gce[0] & 1 != 0 {
                        transparent = Some(gce[3]);
                    }
                } else {
                    r.skip_sub_blocks()?;
                }
            }
            0x2C => {
                let left = usize::from(r.u16()?);
                let top = usize::from(r.u16()?);
                let fw = usize::from(r.u16()?);
                let fh = usize::from(r.u16()?);
                let f = r.u8()?;
                let local = if f & 0x80 != 0 { Some(read_table(&mut r, f & 7)?) } else { None };
                let interlaced = f & 0x40 != 0;
                let table = local.as_ref().or(global.as_ref()).ok_or_else(|| CodecError::new("GIF has no colour table"))?;
                let min_code = r.u8()?;
                let data = r.sub_blocks_partial();
                // Some encoders write a 0x0 logical screen; fall back to the frame's extent.
                let (w, h) = if sw == 0 || sh == 0 { (left + fw, top + fh) } else { (usize::from(sw), usize::from(sh)) };
                if w == 0 || h == 0 || w.saturating_mul(h) > max_pixels {
                    return Err(CodecError::new("GIF dimensions out of range"));
                }
                let indices = lzw_decode(&data, min_code, fw * fh)?;
                let mut out = vec![0u8; w * h * 4];
                let rows = row_order(fh, interlaced);
                for (src_row, &dst_row) in rows.iter().enumerate() {
                    let y = top + dst_row;
                    if y >= h {
                        continue;
                    }
                    for x in 0..fw {
                        let Some(&idx) = indices.get(src_row * fw + x) else { break };
                        let px = left + x;
                        if px >= w || Some(idx) == transparent {
                            continue;
                        }
                        if let Some(c) = table.get(usize::from(idx)) {
                            let o = (y * w + px) * 4;
                            out[o..o + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
                        }
                    }
                }
                return Ok(Rgba8Image { width: w as u32, height: h as u32, pixels: out });
            }
            0x3B => return Err(CodecError::new("GIF has no image")),
            _ => return Err(CodecError::new("bad GIF block")),
        }
    }
}

/// Destination row for each stored row: interlaced GIFs store rows in four passes.
fn row_order(h: usize, interlaced: bool) -> Vec<usize> {
    if !interlaced {
        return (0..h).collect();
    }
    let mut rows = Vec::with_capacity(h);
    for (start, step) in [(0, 8), (4, 8), (2, 4), (1, 2)] {
        rows.extend((start..h).step_by(step));
    }
    rows
}

/// Variable-width LZW as GIF uses it (LSB-first codes, up to 12 bits).
fn lzw_decode(data: &[u8], min_code: u8, expected: usize) -> Result<Vec<u8>, CodecError> {
    if !(1..=11).contains(&min_code) {
        return Err(CodecError::new("bad LZW code size"));
    }
    let clear = 1u16 << min_code;
    let eoi = clear + 1;
    let mut prefix = [0u16; 4096];
    let mut suffix = [0u8; 4096];
    let mut first = [0u8; 4096];
    for i in 0..clear {
        suffix[i as usize] = i as u8;
        first[i as usize] = i as u8;
    }
    let mut out = Vec::with_capacity(expected);
    let mut stack = Vec::with_capacity(4096);
    let mut size = u32::from(min_code) + 1;
    let mut next = eoi + 1;
    let mut prev: Option<u16> = None;
    let (mut buf, mut nbits, mut pos) = (0u32, 0u32, 0usize);
    loop {
        while nbits < size {
            let Some(&b) = data.get(pos) else { return Ok(out) };
            buf |= u32::from(b) << nbits;
            nbits += 8;
            pos += 1;
        }
        let code = (buf & ((1 << size) - 1)) as u16;
        buf >>= size;
        nbits -= size;
        if code == clear {
            size = u32::from(min_code) + 1;
            next = eoi + 1;
            prev = None;
            continue;
        }
        if code == eoi {
            return Ok(out);
        }
        let Some(p) = prev else {
            if code >= clear {
                return Err(CodecError::new("bad first LZW code"));
            }
            out.push(code as u8);
            prev = Some(code);
            continue;
        };
        // KwKwK: a code not yet in the table is the previous string plus its first byte.
        let (walk, extra) = if code < next {
            (code, None)
        } else if code == next {
            (p, Some(first[p as usize]))
        } else {
            return Err(CodecError::new("bad LZW code"));
        };
        stack.clear();
        let mut c = walk;
        while c >= clear {
            stack.push(suffix[c as usize]);
            c = prefix[c as usize];
        }
        stack.push(c as u8);
        out.extend(stack.iter().rev());
        if let Some(e) = extra {
            out.push(e);
        }
        if next < 4096 {
            prefix[next as usize] = p;
            suffix[next as usize] = first[walk as usize];
            first[next as usize] = first[p as usize];
            next += 1;
            if next == (1 << size) && size < 12 {
                size += 1;
            }
        }
        if out.len() >= expected {
            out.truncate(expected);
            return Ok(out);
        }
        prev = Some(code);
    }
}
