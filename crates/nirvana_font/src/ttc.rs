//! TrueType / OpenType Font Collection (`ttcf` v1.0 & v2.0) parser and face extractor.
//!
//! Android and desktop system fonts (NotoSansCJK, PingFang, Cambria, Sitka, etc.) frequently
//! ship as `.ttc` / `.otc` collections containing multiple faces sharing glyph tables.
//! This module parses the `ttcf` header, lists all embedded faces with their `name` metadata,
//! and extracts any face into a standalone valid SFNT (`.ttf`/`.otf`) byte stream with rebased
//! table offsets.
#![forbid(unsafe_code)]

/// Metadata for one face discovered inside a `ttcf` Font Collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtcFaceSummary {
    pub index: usize,
    pub offset: u32,
    pub sfnt_tag: [u8; 4],
    pub num_tables: u16,
    pub family_name: Option<String>,
    pub subfamily_name: Option<String>,
}

/// Parsed TrueType/OpenType Collection header (`ttcf`).
#[derive(Debug, Clone)]
pub struct FontCollection<'a> {
    data: &'a [u8],
    pub major_version: u16,
    pub minor_version: u16,
    pub face_offsets: Vec<u32>,
}

impl<'a> FontCollection<'a> {
    /// Returns `true` if `data` starts with the `ttcf` magic tag.
    pub fn is_ttc(data: &[u8]) -> bool {
        data.len() >= 12 && &data[0..4] == b"ttcf"
    }

    /// Parses a `ttcf` font collection header (v1.0 or v2.0).
    pub fn parse(data: &'a [u8]) -> Result<Self, String> {
        if !Self::is_ttc(data) {
            return Err("not a ttcf font collection".into());
        }
        let major_version = be_u16(data, 4)?;
        let minor_version = be_u16(data, 6)?;
        let num_fonts = be_u32(data, 8)? as usize;
        if num_fonts == 0 || num_fonts > 512 {
            return Err(format!("invalid ttcf face count: {num_fonts}"));
        }
        let table_end = 12usize
            .checked_add(num_fonts.checked_mul(4).ok_or("ttcf offset overflow")?)
            .ok_or("ttcf offset overflow")?;
        if table_end > data.len() {
            return Err("truncated ttcf offset table".into());
        }
        let mut face_offsets = Vec::with_capacity(num_fonts);
        for i in 0..num_fonts {
            let off = be_u32(data, 12 + i * 4)?;
            if (off as usize) + 12 > data.len() {
                return Err(format!("ttcf face {i} offset {off} out of bounds"));
            }
            face_offsets.push(off);
        }
        Ok(Self { data, major_version, minor_version, face_offsets })
    }

    pub fn face_count(&self) -> usize {
        self.face_offsets.len()
    }

    /// Lists summary metadata (family & subfamily names from the `name` table) for every face.
    pub fn list_faces(&self) -> Vec<TtcFaceSummary> {
        let mut out = Vec::with_capacity(self.face_offsets.len());
        for (index, &offset) in self.face_offsets.iter().enumerate() {
            let off = offset as usize;
            if off + 12 > self.data.len() {
                continue;
            }
            let sfnt_tag = [self.data[off], self.data[off + 1], self.data[off + 2], self.data[off + 3]];
            let num_tables = be_u16(self.data, off + 4).unwrap_or(0);
            let (family_name, subfamily_name) = read_face_names(self.data, off, num_tables);
            out.push(TtcFaceSummary {
                index,
                offset,
                sfnt_tag,
                num_tables,
                family_name,
                subfamily_name,
            });
        }
        out
    }

    /// Extracts face `face_index` into a self-contained, 4-byte-aligned standalone SFNT
    /// (`.ttf` / `.otf`) byte buffer with rebased table offsets so any single-face parser can load it.
    pub fn extract_face_sfnt(&self, face_index: usize) -> Result<Vec<u8>, String> {
        let off = *self
            .face_offsets
            .get(face_index)
            .ok_or_else(|| format!("ttcf face index {face_index} out of range"))? as usize;
        if off + 12 > self.data.len() {
            return Err("truncated sfnt offset table inside ttcf".into());
        }
        let num_tables = be_u16(self.data, off + 4)? as usize;
        let dir_end = off + 12 + num_tables * 16;
        if dir_end > self.data.len() {
            return Err("truncated sfnt table directory inside ttcf".into());
        }

        // Collect all table slices belonging to this face.
        let mut tables: Vec<([u8; 4], u32, &[u8])> = Vec::with_capacity(num_tables);
        for t in 0..num_tables {
            let rec = off + 12 + t * 16;
            let tag = [self.data[rec], self.data[rec + 1], self.data[rec + 2], self.data[rec + 3]];
            let checksum = be_u32(self.data, rec + 4)?;
            let tbl_off = be_u32(self.data, rec + 8)? as usize;
            let tbl_len = be_u32(self.data, rec + 12)? as usize;
            let end = tbl_off.checked_add(tbl_len).ok_or("table slice overflow")?;
            if end > self.data.len() {
                return Err(format!("ttcf table {:?} out of bounds", std::str::from_utf8(&tag)));
            }
            tables.push((tag, checksum, &self.data[tbl_off..end]));
        }

        // Assemble standalone SFNT header + rebased table directory + padded table payloads.
        let header_size = 12 + num_tables * 16;
        let mut out = Vec::with_capacity(header_size + tables.iter().map(|t| (t.2.len() + 3) & !3).sum::<usize>());
        out.extend_from_slice(&self.data[off..off + 12]); // sfntVersion, numTables, searchRange, entrySelector, rangeShift

        let mut next_offset = header_size as u32;
        for (tag, checksum, slice) in &tables {
            out.extend_from_slice(tag);
            out.extend_from_slice(&checksum.to_be_bytes());
            out.extend_from_slice(&next_offset.to_be_bytes());
            out.extend_from_slice(&(slice.len() as u32).to_be_bytes());
            let padded = (slice.len() + 3) & !3;
            next_offset = next_offset.saturating_add(padded as u32);
        }
        for (_, _, slice) in tables {
            out.extend_from_slice(slice);
            let pad = (4 - (slice.len() % 4)) % 4;
            for _ in 0..pad {
                out.push(0);
            }
        }
        Ok(out)
    }

    /// Finds the first face matching `family` (case-insensitive) and extracts it as standalone SFNT.
    pub fn find_face_by_family(&self, family: &str) -> Option<(usize, Vec<u8>)> {
        let target = family.trim().to_ascii_lowercase();
        for summary in self.list_faces() {
            if summary
                .family_name
                .as_ref()
                .is_some_and(|n| n.trim().to_ascii_lowercase() == target)
                && let Ok(sfnt) = self.extract_face_sfnt(summary.index)
            {
                return Some((summary.index, sfnt));
            }
        }
        None
    }
}

/// Builds a valid minimal `ttcf` v1.0 collection wrapping multiple standalone SFNT faces (useful for tests & packaging).
pub fn build_ttc_v1(faces: &[&[u8]]) -> Result<Vec<u8>, String> {
    if faces.is_empty() {
        return Err("cannot build empty ttcf".into());
    }
    let header_len = 12 + faces.len() * 4;
    let mut face_headers: Vec<Vec<u8>> = Vec::with_capacity(faces.len());
    let mut all_tables: Vec<(usize, usize, Vec<u8>)> = Vec::new(); // (face_idx, tbl_idx, bytes)

    let mut cur_off = header_len;
    let mut face_offsets = Vec::with_capacity(faces.len());

    // Reserve space for each face's 12-byte sfnt header + 16*num_tables directory.
    for (fi, &face) in faces.iter().enumerate() {
        if face.len() < 12 {
            return Err("invalid sfnt face".into());
        }
        let num_tables = be_u16(face, 4)? as usize;
        let dir_len = 12 + num_tables * 16;
        if dir_len > face.len() {
            return Err("truncated sfnt face directory".into());
        }
        face_offsets.push(cur_off as u32);
        face_headers.push(face[..dir_len].to_vec());
        cur_off += dir_len;

        for t in 0..num_tables {
            let rec = 12 + t * 16;
            let toff = be_u32(face, rec + 8)? as usize;
            let tlen = be_u32(face, rec + 12)? as usize;
            if toff + tlen > face.len() {
                return Err("sfnt table out of bounds".into());
            }
            all_tables.push((fi, t, face[toff..toff + tlen].to_vec()));
        }
    }

    // Pad to 4-byte boundary before table data.
    let pad0 = (4 - (cur_off % 4)) % 4;
    cur_off += pad0;

    let mut payload = Vec::new();
    for (fi, ti, bytes) in all_tables {
        let rec = 12 + ti * 16;
        let abs_off = cur_off as u32;
        face_headers[fi][rec + 8..rec + 12].copy_from_slice(&abs_off.to_be_bytes());
        payload.extend_from_slice(&bytes);
        let pad = (4 - (bytes.len() % 4)) % 4;
        for _ in 0..pad {
            payload.push(0);
        }
        cur_off += bytes.len() + pad;
    }

    let mut out = Vec::with_capacity(cur_off);
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&(faces.len() as u32).to_be_bytes());
    for off in face_offsets {
        out.extend_from_slice(&off.to_be_bytes());
    }
    for hdr in face_headers {
        out.extend_from_slice(&hdr);
    }
    for _ in 0..pad0 {
        out.push(0);
    }
    out.extend_from_slice(&payload);
    Ok(out)
}

fn read_face_names(data: &[u8], face_off: usize, num_tables: u16) -> (Option<String>, Option<String>) {
    let mut name_slice: Option<&[u8]> = None;
    for t in 0..num_tables as usize {
        let rec = face_off + 12 + t * 16;
        if rec + 16 > data.len() {
            break;
        }
        if &data[rec..rec + 4] == b"name" {
            let toff = be_u32(data, rec + 8).unwrap_or(0) as usize;
            let tlen = be_u32(data, rec + 12).unwrap_or(0) as usize;
            if toff + tlen <= data.len() {
                name_slice = Some(&data[toff..toff + tlen]);
            }
            break;
        }
    }
    let Some(tbl) = name_slice else {
        return (None, None);
    };
    if tbl.len() < 6 {
        return (None, None);
    }
    let count = be_u16(tbl, 2).unwrap_or(0) as usize;
    let string_offset = be_u16(tbl, 4).unwrap_or(0) as usize;
    let mut family = None;
    let mut subfamily = None;

    for i in 0..count {
        let rec = 6 + i * 12;
        if rec + 12 > tbl.len() {
            break;
        }
        let platform = be_u16(tbl, rec).unwrap_or(0);
        let name_id = be_u16(tbl, rec + 6).unwrap_or(0);
        let length = be_u16(tbl, rec + 8).unwrap_or(0) as usize;
        let offset = be_u16(tbl, rec + 10).unwrap_or(0) as usize;
        if name_id != 1 && name_id != 2 {
            continue;
        }
        let start = string_offset + offset;
        if start + length > tbl.len() {
            continue;
        }
        let raw = &tbl[start..start + length];
        let decoded = if platform == 3 || platform == 0 {
            let u16s: Vec<u16> = raw
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16(&u16s).ok()
        } else if platform == 1 {
            Some(raw.iter().map(|&b| b as char).collect())
        } else {
            None
        };
        if let Some(s) = decoded {
            if name_id == 1 && family.is_none() {
                family = Some(s);
            } else if name_id == 2 && subfamily.is_none() {
                subfamily = Some(s);
            }
        }
    }
    (family, subfamily)
}

fn be_u16(b: &[u8], o: usize) -> Result<u16, String> {
    if o + 2 > b.len() {
        return Err("unexpected EOF reading u16".into());
    }
    Ok(u16::from_be_bytes([b[o], b[o + 1]]))
}

fn be_u32(b: &[u8], o: usize) -> Result<u32, String> {
    if o + 4 > b.len() {
        return Err("unexpected EOF reading u32".into());
    }
    Ok(u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]))
}
