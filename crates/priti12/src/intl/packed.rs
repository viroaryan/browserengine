//! Data tables stored compressed in the library and unpacked on first use.
//!
//! `tools/pack_intl_data.py` turns a generated table (`pub static NAME: &str = "..."`) into
//! `pub static NAME: PackedStr = PackedStr::new(include_bytes!("packed/name.plz"));`, or,
//! for a table of per-locale sections, a [`PackedSections`]. The first use unpacks the
//! table or section (see `intl::lzma`) and keeps it for the life of the process; later
//! uses are a load. Unpacking is checked against the hash the packer stored.
//!
//! What is packed and what is not: LZMA costs about 100 instructions per byte to unpack,
//! so only tables that are big and used one locale at a time are packed. The word-break
//! dictionaries (3.2 MB, but used whole on a script's first segmentation: unpacking the
//! Chinese/Japanese one took 80 ms) and `LIKELY_SUBTAGS` (read by every first `Intl` call)
//! stay uncompressed.

use std::sync::OnceLock;

/// A UTF-8 text table, unpacked on first use.
pub struct PackedStr {
    blob: &'static [u8],
    text: OnceLock<Box<str>>,
}

impl PackedStr {
    pub const fn new(blob: &'static [u8]) -> Self {
        Self { blob, text: OnceLock::new() }
    }

    /// The table's text.
    pub fn get(&'static self) -> &'static str {
        self.text.get_or_init(|| {
            let bytes = unpack_or_panic(self.blob);
            match String::from_utf8(bytes) {
                Ok(s) => s.into_boxed_str(),
                Err(_) => panic!("packed table is not UTF-8: the library was built from a broken blob"),
            }
        })
    }

    /// Whether the table has been unpacked yet (for tests and size accounting).
    pub fn is_unpacked(&self) -> bool {
        self.text.get().is_some()
    }

    /// Size of the compressed blob in the library.
    pub fn packed_len(&self) -> usize {
        self.blob.len()
    }

    /// Size of the text once unpacked, read from the blob's header.
    pub fn unpacked_len(&self) -> usize {
        super::lzma::unpacked_len(self.blob).unwrap_or(0)
    }
}

/// A text table made of per-locale sections (each starts with an `@id` line), stored as
/// one compressed stream per section so that using a locale unpacks only its section.
///
/// Blob layout (`PLZS`): magic, `u32` section count, then per section a `u16` id length,
/// the id, and the `u32` offset and `u32` length of the section's `PLZ1` blob; then the
/// blobs. A section's text runs from its `@id` line up to the next section's.
pub struct PackedSections {
    blob: &'static [u8],
    index: OnceLock<Vec<SectionEntry>>,
}

struct SectionEntry {
    id: &'static str,
    blob: &'static [u8],
    text: OnceLock<Box<str>>,
}

impl PackedSections {
    pub const fn new(blob: &'static [u8]) -> Self {
        Self { blob, index: OnceLock::new() }
    }

    fn entries(&'static self) -> &'static [SectionEntry] {
        self.index.get_or_init(|| match parse_sections(self.blob) {
            Some(v) => v,
            None => panic!("packed section table has a broken index"),
        })
    }

    /// Number of sections.
    pub fn len(&'static self) -> usize {
        self.entries().len()
    }

    pub fn is_empty(&'static self) -> bool {
        self.entries().is_empty()
    }

    /// The id of section `i` (`en`, `zh-hant`), read from the index without unpacking.
    pub fn id(&'static self, i: usize) -> &'static str {
        self.entries()[i].id
    }

    /// The ids of all sections, in table order.
    pub fn ids(&'static self) -> impl Iterator<Item = &'static str> {
        self.entries().iter().map(|e| e.id)
    }

    /// Section `i`'s whole text, its `@id` line included, unpacked on first use.
    pub fn text(&'static self, i: usize) -> &'static str {
        let e = &self.entries()[i];
        e.text.get_or_init(|| match String::from_utf8(unpack_or_panic(e.blob)) {
            Ok(s) => s.into_boxed_str(),
            Err(_) => panic!("packed section is not UTF-8: the library was built from a broken blob"),
        })
    }

    /// Section `i`'s body: its text after the `@id` line.
    pub fn body(&'static self, i: usize) -> &'static str {
        let t = self.text(i);
        t.find('\n').map_or("", |n| &t[n + 1..])
    }

    /// How many sections have been unpacked so far.
    pub fn unpacked_sections(&'static self) -> usize {
        self.entries().iter().filter(|e| e.text.get().is_some()).count()
    }

    pub fn packed_len(&self) -> usize {
        self.blob.len()
    }
}

fn parse_sections(blob: &'static [u8]) -> Option<Vec<SectionEntry>> {
    if blob.len() < 8 || &blob[..4] != b"PLZS" {
        return None;
    }
    let u16_at = |i: usize| blob.get(i..i + 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])));
    let u32_at = |i: usize| blob.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let n = u32_at(4)?;
    let mut out = Vec::with_capacity(n);
    let mut i = 8;
    for _ in 0..n {
        let l = u16_at(i)?;
        let id = std::str::from_utf8(blob.get(i + 2..i + 2 + l)?).ok()?;
        i += 2 + l;
        let off = u32_at(i)?;
        let len = u32_at(i + 4)?;
        i += 8;
        out.push(SectionEntry { id, blob: blob.get(off..off.checked_add(len)?)?, text: OnceLock::new() });
    }
    Some(out)
}

fn unpack_or_panic(blob: &[u8]) -> Vec<u8> {
    // The blobs are part of the build, so a failure here is a packaging bug that every
    // test of the table would show; there is no page input involved.
    match super::lzma::unpack(blob, true) {
        Ok(v) => v,
        Err(e) => panic!("packed table failed to unpack: {e:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{datetime_data as dt, locale_data as loc};
    use super::*;

    fn texts() -> Vec<(&'static str, &'static PackedStr)> {
        vec![
            ("META_ZONES", &dt::META_ZONES),
            ("DISPLAY_NAMES_EN", &loc::DISPLAY_NAMES_EN),
            ("DISPLAY_NAMES_HI", &loc::DISPLAY_NAMES_HI),
            ("DISPLAY_NAMES_JA", &loc::DISPLAY_NAMES_JA),
            ("DISPLAY_NAMES_AR", &loc::DISPLAY_NAMES_AR),
        ]
    }

    /// Every packed table unpacks to exactly what the packer compressed (the header's
    /// length and FNV hash), with the decoder in `intl::lzma`.
    #[test]
    fn every_table_unpacks_to_its_recorded_hash() {
        for (name, t) in texts() {
            let out = crate::intl::lzma::unpack(t.blob, true);
            assert!(out.is_ok(), "{name}: {out:?}");
            assert_eq!(out.map(|v| v.len()).unwrap_or(0), t.unpacked_len(), "{name}");
            assert!(t.packed_len() * 2 < t.unpacked_len(), "{name} packs poorly");
        }
        for t in [&dt::DATETIME_DATA, &loc::NUMBER_DATA] {
            assert!(t.len() > 50);
            for e in t.entries() {
                assert!(crate::intl::lzma::unpack(e.blob, true).is_ok(), "section {}", e.id);
            }
        }
    }

    /// Sections come back with their own `@id` line, so they put the whole table back
    /// together in order, and looking one up unpacks only that one.
    #[test]
    fn sections_unpack_one_at_a_time() {
        let t = &loc::NUMBER_DATA;
        let i = t.ids().position(|id| id == "de").unwrap_or(usize::MAX);
        assert!(i < t.len());
        assert!(t.text(i).starts_with("@de"));
        assert!(!t.body(i).starts_with('@'));
        assert!(t.unpacked_sections() < t.len());
        for k in 0..t.len() {
            assert!(t.text(k).starts_with(&format!("@{}", t.id(k))));
            assert!(t.text(k).ends_with('\n'));
        }
    }

    #[test]
    fn text_starts_where_the_parsers_expect() {
        assert_eq!(dt::DATETIME_DATA.id(0), "en");
        assert!(dt::DATETIME_DATA.text(0).starts_with("@en\t\n"));
        assert!(loc::DISPLAY_NAMES_FR.get().contains('\t'));
        assert!(loc::DISPLAY_NAMES_FR.is_unpacked());
        // A second `get` hands back the same text without unpacking again.
        assert!(std::ptr::eq(loc::DISPLAY_NAMES_FR.get(), loc::DISPLAY_NAMES_FR.get()));
        assert!(std::ptr::eq(dt::DATETIME_DATA.text(0), dt::DATETIME_DATA.text(0)));
    }

    /// A corrupted blob is refused, not turned into wrong text.
    #[test]
    fn damaged_blob_is_refused() {
        let mut b = loc::DISPLAY_NAMES_EN.blob.to_vec();
        let mid = b.len() / 2;
        b[mid] ^= 0x55;
        assert!(crate::intl::lzma::unpack(&b, true).is_err());
        b.truncate(40);
        assert!(crate::intl::lzma::unpack(&b, true).is_err());
    }
}
