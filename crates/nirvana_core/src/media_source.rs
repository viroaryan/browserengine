//! Media Source Extensions backing store.
//!
//! A page's `MediaSource` / `SourceBuffer` (in the JS engine) appends segment bytes
//! here; the platform player (ExoPlayer on Android) reads them back as one progressive
//! stream per track: the track's init segment followed by its media fragments from a
//! chosen time. The store understands the two MSE byte-stream formats sites use:
//!
//! * fragmented MP4 (ISO BMFF): `ftyp`+`moov` init, then `moof`+`mdat` fragments, whose
//!   times come from `tfdt` and the `trun` / `tfhd` / `trex` sample durations;
//! * WebM: EBML header + `Segment` + `Info` + `Tracks` init, then `Cluster`s, whose
//!   times come from the cluster `Timecode` and its blocks.
//!
//! Appends may split boxes or elements anywhere; incomplete data waits for the next
//! append. A new, different init segment (an adaptive quality switch) starts a new
//! period, and a reader that reaches it reports [`Read::Switch`] so the player can
//! reopen from there. Memory is bounded: the oldest fragments are dropped first, and
//! [`remove`] (the page's `SourceBuffer.remove`) drops fragments it covers.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Container format of a `SourceBuffer`, from its MIME type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    WebM,
    /// MPEG-TS, ADTS AAC, MP3 and other formats without fragment parsing: bytes are kept
    /// in append order and ranges are not computed.
    Other,
}

impl Container {
    pub fn from_mime(mime: &str) -> Self {
        let m = mime.to_ascii_lowercase();
        if m.contains("webm") || m.contains("matroska") {
            Container::WebM
        } else if m.contains("mp4") || m.contains("iso") {
            Container::Mp4
        } else {
            Container::Other
        }
    }
}

/// One media fragment: an MP4 `moof`(+`mdat`…) or a WebM `Cluster`.
#[derive(Debug, Clone)]
struct Frag {
    seq: u64,
    period: u32,
    start: f64,
    end: f64,
    bytes: Vec<u8>,
    complete: bool,
}

#[derive(Debug, Default, Clone)]
struct Mp4State {
    /// track_ID -> timescale
    timescales: HashMap<u32, u32>,
    /// track_ID -> default sample duration (`trex`)
    trex: HashMap<u32, u32>,
}

#[derive(Debug, Clone)]
struct WebmState {
    timecode_scale: f64,
    cluster_tc: f64,
    default_duration: f64,
    /// Bytes before the first cluster of the current period (the init segment).
    in_init: bool,
}

impl Default for WebmState {
    fn default() -> Self {
        Self { timecode_scale: 1_000_000.0, cluster_tc: 0.0, default_duration: 0.0, in_init: true }
    }
}

/// One `SourceBuffer`.
#[derive(Debug)]
pub struct Track {
    pub mime: String,
    pub container: Container,
    /// Init segments by period.
    inits: Vec<Vec<u8>>,
    /// Init bytes being collected (before the first fragment of a period).
    building_init: Vec<u8>,
    frags: VecDeque<Frag>,
    next_seq: u64,
    /// Unparsed tail of the appended bytes.
    pending: Vec<u8>,
    timestamp_offset: f64,
    mp4: Mp4State,
    webm: WebmState,
    /// Total bytes held by fragments.
    held: usize,
    /// MP4: between `ftyp`/`moov` and the next `moof`, boxes belong to the init segment.
    mp4_init_mode: bool,
    /// Boxes that precede a fragment's `moof` (`styp`, `sidx`, `emsg`, `prft`).
    pre: Vec<u8>,
}

impl Track {
    fn new(mime: &str) -> Self {
        Self {
            mime: mime.to_string(),
            container: Container::from_mime(mime),
            inits: Vec::new(),
            building_init: Vec::new(),
            frags: VecDeque::new(),
            next_seq: 0,
            pending: Vec::new(),
            timestamp_offset: 0.0,
            mp4: Mp4State::default(),
            webm: WebmState::default(),
            held: 0,
            mp4_init_mode: false,
            pre: Vec::new(),
        }
    }

    fn period(&self) -> u32 {
        self.inits.len().saturating_sub(1) as u32
    }

    /// Finishes collecting an init segment: a repeat of the current one is dropped, a
    /// different one starts a new period.
    fn commit_init(&mut self) {
        if self.building_init.is_empty() {
            return;
        }
        let init = std::mem::take(&mut self.building_init);
        let init = if self.container == Container::WebM { webm_stream_init(&init) } else { init };
        if self.inits.last() != Some(&init) {
            self.inits.push(init);
        }
    }

    fn start_frag(&mut self, start: f64) {
        self.commit_init();
        if let Some(last) = self.frags.back_mut() {
            last.complete = true;
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let period = self.period();
        let bytes = std::mem::take(&mut self.pre);
        self.held += bytes.len();
        self.frags.push_back(Frag { seq, period, start, end: start, bytes, complete: false });
    }

    /// Adds bytes of the current fragment (or of the init segment before any fragment).
    fn push_bytes(&mut self, b: &[u8], to_init: bool) {
        if to_init || self.frags.is_empty() {
            self.building_init.extend_from_slice(b);
        } else if let Some(f) = self.frags.back_mut() {
            f.bytes.extend_from_slice(b);
            self.held += b.len();
        }
    }

    fn extend_end(&mut self, end: f64) {
        if let Some(f) = self.frags.back_mut()
            && end > f.end
        {
            f.end = end;
        }
    }

    fn append(&mut self, data: &[u8]) {
        self.pending.extend_from_slice(data);
        let pending = std::mem::take(&mut self.pending);
        let used = match self.container {
            Container::Mp4 => self.parse_mp4(&pending),
            Container::WebM => self.parse_webm(&pending),
            Container::Other => {
                if self.frags.is_empty() {
                    self.inits.push(Vec::new());
                    self.start_frag(0.0);
                }
                self.push_bytes(&pending, false);
                pending.len()
            }
        };
        self.pending = pending[used..].to_vec();
    }

    // ---------------------------------------------------------------- MP4

    fn parse_mp4(&mut self, d: &[u8]) -> usize {
        let mut p = 0usize;
        while p + 8 <= d.len() {
            let size32 = be32(d, p) as u64;
            let ty = [d[p + 4], d[p + 5], d[p + 6], d[p + 7]];
            let (hdr, size) = match size32 {
                1 if p + 16 <= d.len() => (16, u64::from_be_bytes(d[p + 8..p + 16].try_into().unwrap_or([0; 8]))),
                1 => break,
                0 => break, // "to end of file" cannot be framed in a live stream
                s => (8, s),
            };
            if size < hdr as u64 {
                // Corrupt framing: drop everything rather than loop.
                return d.len();
            }
            let Some(end) = usize::try_from(size).ok().and_then(|s| p.checked_add(s)) else { return d.len() };
            if end > d.len() {
                break;
            }
            let body = &d[p + hdr..end];
            match &ty {
                b"ftyp" => {
                    // A new init segment: everything up to the next moof belongs to it.
                    self.building_init.clear();
                    if let Some(last) = self.frags.back_mut() {
                        last.complete = true;
                    }
                    self.building_init.extend_from_slice(&d[p..end]);
                    self.mp4_init_mode = true;
                }
                b"moov" => {
                    self.parse_moov(body);
                    if !self.mp4_init_mode {
                        self.building_init.clear();
                        if let Some(last) = self.frags.back_mut() {
                            last.complete = true;
                        }
                    }
                    self.building_init.extend_from_slice(&d[p..end]);
                    self.mp4_init_mode = true;
                }
                b"moof" => {
                    self.mp4_init_mode = false;
                    let (start, dur) = self.moof_times(body);
                    let start = start + self.timestamp_offset;
                    self.start_frag(start);
                    self.extend_end(start + dur);
                    self.push_bytes(&d[p..end], false);
                }
                // Segment-level boxes travel with the fragment that follows them.
                b"styp" | b"sidx" | b"emsg" | b"prft" | b"ssix" => self.pre.extend_from_slice(&d[p..end]),
                _ => {
                    let to_init = self.mp4_init_mode;
                    self.push_bytes(&d[p..end], to_init);
                }
            }
            p = end;
        }
        p
    }

    fn parse_moov(&mut self, moov: &[u8]) {
        for (t, b) in boxes(moov) {
            match &t {
                b"trak" => {
                    let id = child(b, b"tkhd").and_then(|tk| {
                        let v = *tk.first()?;
                        let o = if v == 1 { 4 + 16 } else { 4 + 8 };
                        tk.get(o..o + 4).map(|x| be32(x, 0))
                    });
                    let scale = child(b, b"mdia").and_then(|m| child(m, b"mdhd")).and_then(|md| {
                        let v = *md.first()?;
                        let o = if v == 1 { 4 + 16 } else { 4 + 8 };
                        md.get(o..o + 4).map(|x| be32(x, 0))
                    });
                    if let (Some(id), Some(scale)) = (id, scale) {
                        self.mp4.timescales.insert(id, scale.max(1));
                    }
                }
                b"mvex" => {
                    for (t, x) in boxes(b) {
                        if &t == b"trex" && x.len() >= 20 {
                            self.mp4.trex.insert(be32(x, 4), be32(x, 16));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// (start seconds, duration seconds) of a `moof`, from its first `traf`.
    fn moof_times(&self, moof: &[u8]) -> (f64, f64) {
        let mut best: Option<(f64, f64)> = None;
        for (t, traf) in boxes(moof) {
            if &t != b"traf" {
                continue;
            }
            let Some(tfhd) = child(traf, b"tfhd") else { continue };
            if tfhd.len() < 8 {
                continue;
            }
            let flags = be32(tfhd, 0) & 0x00FF_FFFF;
            let track = be32(tfhd, 4);
            let mut o = 8;
            if flags & 0x01 != 0 {
                o += 8;
            }
            if flags & 0x02 != 0 {
                o += 4;
            }
            let mut default_dur = self.mp4.trex.get(&track).copied().unwrap_or(0);
            if flags & 0x08 != 0
                && let Some(x) = tfhd.get(o..o + 4)
            {
                default_dur = be32(x, 0);
            }
            let scale = self.mp4.timescales.get(&track).copied().unwrap_or(90_000) as f64;
            let base = child(traf, b"tfdt").map_or(0u64, |t| {
                if t.first() == Some(&1) {
                    t.get(4..12).map_or(0, |x| u64::from_be_bytes(x.try_into().unwrap_or([0; 8])))
                } else {
                    t.get(4..8).map_or(0, |x| be32(x, 0) as u64)
                }
            });
            let mut total = 0u64;
            for (t, trun) in boxes(traf) {
                if &t != b"trun" || trun.len() < 8 {
                    continue;
                }
                let f = be32(trun, 0) & 0x00FF_FFFF;
                let count = be32(trun, 4) as usize;
                let mut q = 8;
                if f & 0x01 != 0 {
                    q += 4;
                }
                if f & 0x04 != 0 {
                    q += 4;
                }
                let per = [0x100, 0x200, 0x400, 0x800].iter().filter(|&&b| f & b != 0).count() * 4;
                if f & 0x100 == 0 {
                    total += default_dur as u64 * count as u64;
                    continue;
                }
                for i in 0..count.min(1 << 20) {
                    let at = q + i * per;
                    match trun.get(at..at + 4) {
                        Some(x) => total += be32(x, 0) as u64,
                        None => break,
                    }
                }
            }
            let cand = (base as f64 / scale, total as f64 / scale);
            best = Some(match best {
                Some(b) if b.1 >= cand.1 => b,
                _ => cand,
            });
        }
        best.unwrap_or((0.0, 0.0))
    }

    // ---------------------------------------------------------------- WebM

    fn parse_webm(&mut self, d: &[u8]) -> usize {
        let mut p = 0usize;
        loop {
            let Some((id, id_len)) = ebml_id(&d[p..]) else { break };
            let Some((size, size_len)) = ebml_size(&d[p + id_len..]) else { break };
            let hdr = id_len + size_len;
            match id {
                0x1A45DFA3 => {
                    // EBML header: a (new) init segment begins.
                    let Some(end) = known_end(p, hdr, size, d.len()) else { break };
                    if let Some(last) = self.frags.back_mut() {
                        last.complete = true;
                    }
                    self.building_init.clear();
                    self.webm.in_init = true;
                    self.push_bytes(&d[p..end], true);
                    p = end;
                }
                // Masters entered without consuming their body: Segment, Tracks, TrackEntry, Info, BlockGroup.
                0x18538067 | 0x1654AE6B | 0xAE | 0x1549A966 | 0xA0 => {
                    let in_init = self.webm.in_init;
                    self.push_bytes(&d[p..p + hdr], in_init);
                    p += hdr;
                }
                0x1F43B675 => {
                    // Cluster: a new fragment. Its start comes from the Timecode child.
                    self.webm.in_init = false;
                    self.start_frag(f64::NAN);
                    self.push_bytes(&d[p..p + hdr], false);
                    p += hdr;
                }
                _ => {
                    let Some(end) = known_end(p, hdr, size, d.len()) else { break };
                    let body = &d[p + hdr..end];
                    match id {
                        0x2AD7B1 => self.webm.timecode_scale = uint(body) as f64,
                        0x23E383 if self.webm.default_duration == 0.0 => self.webm.default_duration = uint(body) as f64,
                        0xE7 => {
                            let tc = uint(body) as f64;
                            self.webm.cluster_tc = tc;
                            let start = tc * self.webm.timecode_scale / 1e9 + self.timestamp_offset;
                            if let Some(f) = self.frags.back_mut()
                                && f.start.is_nan()
                            {
                                f.start = start;
                                f.end = start;
                            }
                        }
                        0xA3 | 0xA1 => {
                            // (Simple)Block: track vint, then a signed 16-bit relative timecode.
                            if let Some((_, tl)) = ebml_size(body)
                                && let Some(x) = body.get(tl..tl + 2)
                            {
                                let rel = i16::from_be_bytes([x[0], x[1]]) as f64;
                                let t = (self.webm.cluster_tc + rel) * self.webm.timecode_scale / 1e9 + self.timestamp_offset;
                                let frame = if self.webm.default_duration > 0.0 { self.webm.default_duration / 1e9 } else { 0.02 };
                                self.extend_end(t + frame);
                            }
                        }
                        _ => {}
                    }
                    let in_init = self.webm.in_init;
                    // The init's Cues/SeekHead/Tags are not needed by the player.
                    if !(in_init && matches!(id, 0x1C53BB6B | 0x1254C367)) {
                        self.push_bytes(&d[p..end], in_init);
                    }
                    p = end;
                }
            }
        }
        p
    }

    // ---------------------------------------------------------------- queries

    fn ranges(&self) -> Vec<(f64, f64)> {
        let mut spans: Vec<(f64, f64)> =
            self.frags.iter().filter(|f| f.start.is_finite() && f.end > f.start).map(|f| (f.start, f.end)).collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out: Vec<(f64, f64)> = Vec::new();
        for (s, e) in spans {
            match out.last_mut() {
                // Gaps under 150 ms are rounding between fragments, not holes.
                Some(last) if s <= last.1 + 0.15 => last.1 = last.1.max(e),
                _ => out.push((s, e)),
            }
        }
        out
    }

    fn evict(&mut self, keep_from: Option<u64>) {
        while self.held > MAX_TRACK_BYTES && self.frags.len() > 2 {
            if keep_from.is_some_and(|k| self.frags.front().is_some_and(|f| f.seq >= k)) {
                break;
            }
            if let Some(f) = self.frags.pop_front() {
                self.held -= f.bytes.len();
            }
        }
    }
}

/// Fragments beyond this many bytes per track are dropped, oldest first.
const MAX_TRACK_BYTES: usize = 160 << 20;

fn known_end(p: usize, hdr: usize, size: Option<u64>, len: usize) -> Option<usize> {
    let size = usize::try_from(size?).ok()?;
    let end = p.checked_add(hdr)?.checked_add(size)?;
    (end <= len).then_some(end)
}

/// EBML element ID (marker bits kept), and its length.
fn ebml_id(d: &[u8]) -> Option<(u32, usize)> {
    let b = *d.first()?;
    let len = (b.leading_zeros() + 1) as usize;
    if len > 4 || d.len() < len {
        return None;
    }
    Some((d[..len].iter().fold(0u32, |a, &x| (a << 8) | x as u32), len))
}

/// EBML size vint: `None` value for "unknown size" (all ones).
fn ebml_size(d: &[u8]) -> Option<(Option<u64>, usize)> {
    let b = *d.first()?;
    if b == 0 {
        return None;
    }
    let len = (b.leading_zeros() + 1) as usize;
    if d.len() < len {
        return None;
    }
    let mut v = (b as u64) & (0xFFu64 >> len);
    for &x in &d[1..len] {
        v = (v << 8) | x as u64;
    }
    let all_ones = (1u64 << (7 * len)) - 1;
    Some((if v == all_ones { None } else { Some(v) }, len))
}

fn uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0u64, |a, &x| (a << 8) | x as u64)
}

/// A WebM init segment fit to start a stream: the Segment size becomes "unknown" and
/// SeekHead becomes Void, so the player never seeks to file offsets that don't exist.
fn webm_stream_init(init: &[u8]) -> Vec<u8> {
    let mut out = init.to_vec();
    let mut p = 0usize;
    while let Some((id, id_len)) = ebml_id(&out[p..]) {
        let Some((size, size_len)) = ebml_size(&out[p + id_len..]) else { break };
        match id {
            0x18538067 => {
                // Unknown size, same vint length.
                let s = p + id_len;
                out[s] = 0xFF >> (size_len - 1);
                for b in &mut out[s + 1..s + size_len] {
                    *b = 0xFF;
                }
                p += id_len + size_len;
            }
            0x114D9B74 => {
                // SeekHead -> Void (0xEC) with a size vint widened to keep the length.
                let Some(size) = size else { break };
                let total = id_len + size_len + size as usize;
                let vlen = id_len + size_len - 1;
                if vlen > 8 || p + total > out.len() {
                    break;
                }
                out[p] = 0xEC;
                let mut v = size;
                for i in (0..vlen).rev() {
                    out[p + 1 + i] = (v & 0xFF) as u8;
                    v >>= 8;
                }
                out[p + 1] |= 0x80 >> (vlen - 1);
                p += total;
            }
            _ => match size {
                Some(sz) => p += id_len + size_len + sz as usize,
                None => break,
            },
        }
        if p >= out.len() {
            break;
        }
    }
    out
}

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn boxes(d: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= d.len() {
        let s = be32(d, p) as usize;
        let t = [d[p + 4], d[p + 5], d[p + 6], d[p + 7]];
        let (h, s) = match s {
            1 if p + 16 <= d.len() => (16, u64::from_be_bytes(d[p + 8..p + 16].try_into().unwrap_or([0; 8])) as usize),
            0 => (8, d.len() - p),
            s => (8, s),
        };
        if s < h || p + s > d.len() {
            break;
        }
        out.push((t, &d[p + h..p + s]));
        p += s;
    }
    out
}

fn child<'a>(d: &'a [u8], t: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(d).into_iter().find(|(x, _)| x == t).map(|(_, b)| b)
}

// -------------------------------------------------------------------- registry

#[derive(Debug, Default)]
struct Source {
    tracks: Vec<Track>,
    duration: f64,
    ended: bool,
    /// The JS realm that created this source (`__nirvanaRealmId`); 0 when unknown.
    /// When that realm is gone (a navigation destroyed it, the tab closed) its sources
    /// are dropped by [`close_owner`] so a page's media can't stay in memory forever.
    owner: u64,
}

#[derive(Debug)]
struct Reader {
    source: u64,
    track: usize,
    period: u32,
    next_seq: u64,
    offset: usize,
    init_sent: usize,
}

#[derive(Default)]
struct Registry {
    next_id: u64,
    sources: HashMap<u64, Source>,
    readers: HashMap<u64, Reader>,
}

fn registry() -> MutexGuard<'static, Registry> {
    static REG: OnceLock<Mutex<Registry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(Registry { next_id: 1, ..Default::default() })).lock().unwrap_or_else(|p| p.into_inner())
}

/// Creates a media source and returns its id. Owned by realm 0 (nobody cleans it up;
/// only tests should use this).
pub fn create() -> u64 {
    create_with_owner(0)
}

/// Creates a media source owned by the realm `owner` (the JS realm id).
pub fn create_with_owner(owner: u64) -> u64 {
    let mut r = registry();
    let id = r.next_id;
    r.next_id += 1;
    r.sources.insert(id, Source { duration: f64::NAN, owner, ..Default::default() });
    id
}

/// Drops a media source, its bytes and its readers.
pub fn close(source: u64) {
    let mut r = registry();
    r.sources.remove(&source);
    r.readers.retain(|_, rd| rd.source != source);
}

/// Drops every media source created by realm `owner`, with its bytes and readers.
/// Called when that realm is destroyed (a navigation) so a page that built a
/// `MediaSource` and never closed it can't leave up to `MAX_TRACK_BYTES` per track
/// alive in the process-wide registry.
pub fn close_owner(owner: u64) {
    if owner == 0 {
        return;
    }
    let mut r = registry();
    let dead: Vec<u64> = r
        .sources
        .iter()
        .filter(|(_, s)| s.owner == owner)
        .map(|(id, _)| *id)
        .collect();
    for id in &dead {
        r.sources.remove(id);
    }
    r.readers.retain(|_, rd| !dead.contains(&rd.source));
}

/// Adds a `SourceBuffer` of `mime`; returns its index.
pub fn add_track(source: u64, mime: &str) -> Option<usize> {
    let mut r = registry();
    let s = r.sources.get_mut(&source)?;
    s.tracks.push(Track::new(mime));
    Some(s.tracks.len() - 1)
}

/// Appends segment bytes; returns the track's buffered ranges in seconds.
pub fn append(source: u64, track: usize, data: &[u8], timestamp_offset: f64) -> Vec<(f64, f64)> {
    let mut r = registry();
    let keep = r.readers.values().filter(|rd| rd.source == source && rd.track == track).map(|rd| rd.next_seq).min();
    let Some(t) = r.sources.get_mut(&source).and_then(|s| s.tracks.get_mut(track)) else { return Vec::new() };
    t.timestamp_offset = if timestamp_offset.is_finite() { timestamp_offset } else { 0.0 };
    t.append(data);
    t.evict(keep);
    t.ranges()
}

/// Buffered ranges of a track.
pub fn buffered(source: u64, track: usize) -> Vec<(f64, f64)> {
    registry().sources.get(&source).and_then(|s| s.tracks.get(track)).map(Track::ranges).unwrap_or_default()
}

/// `SourceBuffer.remove(start, end)`: drops complete fragments inside the range.
pub fn remove(source: u64, track: usize, start: f64, end: f64) -> Vec<(f64, f64)> {
    let mut r = registry();
    let Some(t) = r.sources.get_mut(&source).and_then(|s| s.tracks.get_mut(track)) else { return Vec::new() };
    let before = t.frags.len();
    let mut kept = VecDeque::with_capacity(before);
    let mut held = 0usize;
    let n = t.frags.len();
    for (i, f) in std::mem::take(&mut t.frags).into_iter().enumerate() {
        // Never drop the fragment still being written.
        if i + 1 < n && f.complete && f.start >= start && f.end <= end {
            continue;
        }
        held += f.bytes.len();
        kept.push_back(f);
    }
    t.frags = kept;
    t.held = held;
    t.ranges()
}

/// `SourceBuffer.changeType(mime)`: later appends are parsed as the new format (its init
/// segment starts a new period).
pub fn change_type(source: u64, track: usize, mime: &str) {
    let mut r = registry();
    if let Some(t) = r.sources.get_mut(&source).and_then(|s| s.tracks.get_mut(track)) {
        t.mime = mime.to_string();
        t.container = Container::from_mime(mime);
        t.pending.clear();
        t.pre.clear();
        t.mp4 = Mp4State::default();
        t.webm = WebmState::default();
        t.mp4_init_mode = false;
    }
}

/// `MediaSource.endOfStream()`.
pub fn end_of_stream(source: u64) {
    let mut r = registry();
    if let Some(s) = r.sources.get_mut(&source) {
        s.ended = true;
        for t in &mut s.tracks {
            t.commit_init();
            if let Some(f) = t.frags.back_mut() {
                f.complete = true;
            }
        }
        // If the page never set a duration, pin it to the buffered end now: like a
        // real browser, the stream's duration stops growing at endOfStream.
        if !s.duration.is_finite() {
            let end = s.tracks.iter().flat_map(|t| t.ranges()).map(|(_, e)| e).fold(f64::NEG_INFINITY, f64::max);
            if end.is_finite() {
                s.duration = end;
            }
        }
    }
}

/// `MediaSource.duration` as set by the page.
pub fn set_duration(source: u64, duration: f64) {
    if let Some(s) = registry().sources.get_mut(&source) {
        s.duration = duration;
        s.ended = false;
    }
}

/// What a player needs to know about a media source.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    /// (mime, buffered ranges) per track.
    pub tracks: Vec<(String, Vec<(f64, f64)>)>,
    pub duration: f64,
    pub ended: bool,
}

pub fn info(source: u64) -> Option<Info> {
    let r = registry();
    let s = r.sources.get(&source)?;
    Some(Info { tracks: s.tracks.iter().map(|t| (t.mime.clone(), t.ranges())).collect(), duration: s.duration, ended: s.ended })
}

/// Opens a reader on a track starting at the fragment that covers `time` (or the first
/// fragment after it, or the oldest one). Returns `None` until the track has an init
/// segment and a fragment to start from.
pub fn open_reader(source: u64, track: usize, time: f64) -> Option<u64> {
    let mut r = registry();
    let t = r.sources.get(&source)?.tracks.get(track)?;
    if t.inits.is_empty() && t.container != Container::Other {
        return None;
    }
    let pick = t
        .frags
        .iter()
        .find(|f| f.start <= time && time < f.end)
        .or_else(|| t.frags.iter().filter(|f| f.start >= time).min_by(|a, b| a.start.total_cmp(&b.start)))
        .or_else(|| t.frags.front())?;
    let (period, seq) = (pick.period, pick.seq);
    let id = r.next_id;
    r.next_id += 1;
    r.readers.insert(id, Reader { source, track, period, next_seq: seq, offset: 0, init_sent: 0 });
    Some(id)
}

pub fn close_reader(reader: u64) {
    registry().readers.remove(&reader);
}

/// The result of [`read`].
#[derive(Debug, Clone, PartialEq)]
pub enum Read {
    Data(Vec<u8>),
    /// No new bytes yet; try again shortly.
    Wait,
    /// The stream ended (`endOfStream`).
    Eof,
    /// The next fragment belongs to a new init segment: reopen at this time.
    Switch(f64),
}

/// Reads up to `max` bytes: the init segment, then fragments in append order.
pub fn read(reader: u64, max: usize) -> Read {
    let mut r = registry();
    let Some(rd) = r.readers.get(&reader) else { return Read::Eof };
    let (source, track, period) = (rd.source, rd.track, rd.period);
    let (mut next_seq, mut offset, mut init_sent) = (rd.next_seq, rd.offset, rd.init_sent);
    let Some(s) = r.sources.get(&source) else { return Read::Eof };
    let ended = s.ended;
    let Some(t) = s.tracks.get(track) else { return Read::Eof };
    let mut out = Vec::new();
    let init = t.inits.get(period as usize).map(Vec::as_slice).unwrap_or(&[]);
    if init_sent < init.len() {
        let n = (init.len() - init_sent).min(max);
        out.extend_from_slice(&init[init_sent..init_sent + n]);
        init_sent += n;
    }
    let mut result = None;
    while out.len() < max {
        // The fragment to read: `next_seq`, or the oldest still held if it was dropped.
        let Some(f) = t.frags.iter().find(|f| f.seq >= next_seq) else {
            if ended {
                result = Some(Read::Eof);
            }
            break;
        };
        if f.seq != next_seq {
            next_seq = f.seq;
            offset = 0;
        }
        if f.period != period {
            result = Some(Read::Switch(f.start));
            break;
        }
        if offset < f.bytes.len() {
            let n = (f.bytes.len() - offset).min(max - out.len());
            out.extend_from_slice(&f.bytes[offset..offset + n]);
            offset += n;
        } else if f.complete || ended {
            next_seq += 1;
            offset = 0;
        } else {
            break;
        }
    }
    if let Some(rd) = r.readers.get_mut(&reader) {
        rd.next_seq = next_seq;
        rd.offset = offset;
        rd.init_sent = init_sent;
    }
    if !out.is_empty() {
        Read::Data(out)
    } else {
        result.unwrap_or(Read::Wait)
    }
}
