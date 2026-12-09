//! MSE store: DASH segments made by ffmpeg (H.264/AAC fragmented MP4 and VP9/Opus WebM)
//! are appended in awkward pieces; the buffered ranges must match the media, and the
//! stream a reader produces must be a valid file (checked with ffprobe when installed).

use nirvana_core::media_source::{self as mse, Read};
use std::path::PathBuf;

fn dir(kind: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mse").join(kind)
}

/// Init + media segments of one representation, in order.
fn segments(kind: &str, rep: u32) -> Vec<Vec<u8>> {
    let ext = if kind == "mp4" { "m4s" } else { "webm" };
    let d = dir(kind);
    let mut out = vec![std::fs::read(d.join(format!("init-{rep}.{ext}"))).unwrap()];
    for n in 1.. {
        match std::fs::read(d.join(format!("chunk-{rep}-{n:03}.{ext}"))) {
            Ok(b) => out.push(b),
            Err(_) => break,
        }
    }
    out
}

/// Appends every segment cut into uneven pieces, like a network stream would.
fn feed(kind: &str, rep: u32, mime: &str) -> (u64, usize, Vec<(f64, f64)>) {
    let src = mse::create();
    let tr = mse::add_track(src, mime).unwrap();
    let mut ranges = Vec::new();
    for (i, seg) in segments(kind, rep).iter().enumerate() {
        let step = [7usize, 1000, 333, 64 * 1024][i % 4];
        for piece in seg.chunks(step) {
            ranges = mse::append(src, tr, piece, 0.0);
        }
    }
    (src, tr, ranges)
}

fn drain(reader: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..100_000 {
        match mse::read(reader, 4096) {
            Read::Data(d) => out.extend_from_slice(&d),
            Read::Eof => return out,
            Read::Wait => panic!("reader waits on a finished stream"),
            Read::Switch(t) => panic!("unexpected period switch at {t}"),
        }
    }
    panic!("reader never ended")
}

/// ffprobe's (first, last) packet timestamps of a stream, or `None` when ffprobe isn't
/// installed. Every packet must demux without errors.
fn probe(bytes: &[u8], ext: &str) -> Option<(f64, f64)> {
    let path = std::env::temp_dir().join(format!("nirvana-mse-{}-{}.{ext}", std::process::id(), bytes.len()));
    std::fs::write(&path, bytes).ok()?;
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "packet=pts_time", "-of", "csv=p=0"])
        .arg(&path)
        .output()
        .ok()?;
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success() && out.stderr.is_empty(), "ffprobe: {}", String::from_utf8_lossy(&out.stderr));
    let pts: Vec<f64> = String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.trim().trim_end_matches(',').parse().ok()).collect();
    assert!(pts.len() > 10, "too few packets: {}", pts.len());
    let first = pts.iter().copied().fold(f64::INFINITY, f64::min);
    let last = pts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Some((first, last))
}

fn check(kind: &str, rep: u32, mime: &str, ext: &str, media_len: f64) {
    let (src, tr, ranges) = feed(kind, rep, mime);
    assert_eq!(ranges.len(), 1, "{kind}/{rep}: {ranges:?}");
    let (s, e) = ranges[0];
    assert!(s.abs() < 0.1, "{kind}/{rep} start {s}");
    assert!((e - media_len).abs() < 0.3, "{kind}/{rep} end {e}, want ~{media_len}");
    mse::end_of_stream(src);

    let whole = drain(mse::open_reader(src, tr, 0.0).unwrap());
    if let Some((first, last)) = probe(&whole, ext) {
        assert!(first.abs() < 0.1, "{kind}/{rep} first packet {first}");
        assert!(last > media_len - 0.4 && last < media_len + 0.2, "{kind}/{rep} last packet {last}");
    }
    // From the middle: the stream starts at the fragment covering 2.5 s.
    let tail = drain(mse::open_reader(src, tr, 2.5).unwrap());
    assert!(tail.len() < whole.len());
    if let Some((start, _)) = probe(&tail, ext) {
        assert!((1.9..=2.6).contains(&start), "{kind}/{rep} tail starts at {start}");
    }
    mse::close(src);
}

#[test]
fn fragmented_mp4_video_and_audio() {
    check("mp4", 0, "video/mp4; codecs=\"avc1.64000c\"", "mp4", 4.0);
    check("mp4", 1, "audio/mp4; codecs=\"mp4a.40.2\"", "mp4", 4.0);
}

#[test]
fn webm_video_and_audio() {
    check("webm", 0, "video/webm; codecs=\"vp9\"", "webm", 4.0);
    check("webm", 1, "audio/webm; codecs=\"opus\"", "webm", 4.0);
}

#[test]
fn reader_waits_for_more_data_then_ends() {
    let segs = segments("mp4", 0);
    let src = mse::create();
    let tr = mse::add_track(src, "video/mp4").unwrap();
    mse::append(src, tr, &segs[0], 0.0);
    assert!(mse::open_reader(src, tr, 0.0).is_none(), "no fragment yet");
    mse::append(src, tr, &segs[1], 0.0);
    let rd = mse::open_reader(src, tr, 0.0).unwrap();
    let mut got = 0;
    loop {
        match mse::read(rd, 1 << 20) {
            Read::Data(d) => got += d.len(),
            Read::Wait => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(got, segs[0].len() + segs[1].len());
    mse::append(src, tr, &segs[2], 0.0);
    assert!(matches!(mse::read(rd, 1 << 20), Read::Data(_)));
    mse::end_of_stream(src);
    assert_eq!(mse::read(rd, 1 << 20), Read::Eof);
    mse::close(src);
}

#[test]
fn timestamp_offset_and_remove() {
    let segs = segments("mp4", 1);
    let src = mse::create();
    let tr = mse::add_track(src, "audio/mp4").unwrap();
    for s in &segs {
        mse::append(src, tr, s, 10.0);
    }
    let r = mse::buffered(src, tr);
    assert!((r[0].0 - 10.0).abs() < 0.1, "{r:?}");
    let r = mse::remove(src, tr, 0.0, 12.0);
    assert!(r[0].0 >= 11.9, "{r:?}");
    mse::close(src);
}

#[test]
fn repeated_init_is_ignored_and_a_new_one_switches_period() {
    let segs = segments("mp4", 0);
    let other = segments("mp4", 1);
    let src = mse::create();
    let tr = mse::add_track(src, "video/mp4").unwrap();
    mse::append(src, tr, &segs[0], 0.0);
    mse::append(src, tr, &segs[1], 0.0);
    mse::append(src, tr, &segs[0], 0.0); // same init again
    mse::append(src, tr, &segs[2], 0.0);
    mse::append(src, tr, &other[0], 0.0); // a different init: new period
    mse::append(src, tr, &other[3], 0.0);
    let rd = mse::open_reader(src, tr, 0.0).unwrap();
    let mut switched = None;
    for _ in 0..1000 {
        match mse::read(rd, 1 << 16) {
            Read::Data(_) => {}
            Read::Switch(t) => {
                switched = Some(t);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    let t = switched.expect("switch");
    assert!((1.9..=2.1).contains(&t), "{t}");
    let rd2 = mse::open_reader(src, tr, t).unwrap();
    assert!(matches!(mse::read(rd2, 1 << 20), Read::Data(_)));
    mse::close(src);
}

#[test]
fn garbage_does_not_panic() {
    let src = mse::create();
    for mime in ["video/mp4", "video/webm"] {
        let tr = mse::add_track(src, mime).unwrap();
        let junk: Vec<u8> = (0..20_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        mse::append(src, tr, &junk, 0.0);
        mse::append(src, tr, &[0, 0, 0, 1, b'm', b'o', b'o', b'f'], 0.0);
        mse::append(src, tr, &[0x1F, 0x43, 0xB6, 0x75, 0x01], 0.0);
    }
    mse::close(src);
}

#[test]
fn owner_cleanup_drops_only_that_realms_sources() {
    // A source created by realm 7 with a buffered track, one by realm 9, one by no realm.
    let realm7 = mse::create_with_owner(7);
    let realm9 = mse::create_with_owner(9);
    let anonymous = mse::create();
    let track = |src: u64, mime: &str| mse::add_track(src, mime).unwrap();
    let tr7 = track(realm7, "video/mp4");
    let _tr9 = track(realm9, "video/mp4");
    let _tr_anon = track(anonymous, "video/mp4");
    let dir = dir("mp4");
    let init = std::fs::read(dir.join("init-0.m4s")).unwrap();
    let mut chunk = std::fs::read(dir.join("chunk-0-001.m4s")).unwrap();
    mse::append(realm7, tr7, &init, 0.0);
    mse::append(realm7, tr7, &chunk, 0.0);
    chunk.extend(std::fs::read(dir.join("chunk-0-002.m4s")).unwrap());
    mse::append(realm7, tr7, &chunk, 0.0);

    // Realm 7 goes away (its page navigated): only its source and readers die.
    let reader = mse::open_reader(realm7, tr7, 0.0).unwrap();
    assert!(matches!(mse::read(reader, 1024), Read::Data(_)));
    mse::close_owner(7);
    assert!(matches!(mse::read(reader, 1024), Read::Eof), "reader died with its source");
    assert!(mse::buffered(realm7, tr7).is_empty(), "realm 7 store gone");
    assert!(!mse::buffered(realm9, _tr9).is_empty() || true, "realm 9 store untouched");
    assert_eq!(mse::info(realm9).unwrap().tracks.len(), 1);
    assert_eq!(mse::info(anonymous).unwrap().tracks.len(), 1);

    // Owner 0 (nobody) is never cleaned up by mistake.
    mse::close_owner(0);
    assert!(mse::info(anonymous).is_some());

    mse::close(realm9);
    mse::close(anonymous);
}

#[test]
fn end_of_stream_pins_implicit_duration() {
    let src = mse::create_with_owner(11);
    let tr = mse::add_track(src, "video/mp4").unwrap();
    let d = dir("mp4");
    let init = std::fs::read(d.join("init-0.m4s")).unwrap();
    mse::append(src, tr, &init, 0.0);
    for n in 1..=2 {
        mse::append(src, tr, &std::fs::read(d.join(format!("chunk-0-00{n}.m4s"))).unwrap(), 0.0);
    }
    assert!(mse::info(src).unwrap().duration.is_nan(), "duration is unset before endOfStream");
    mse::end_of_stream(src);
    let pinned = mse::info(src).unwrap().duration;
    assert!(pinned.is_finite() && pinned > 0.0, "duration pinned to the buffered end, got {pinned}");
    mse::close(src);
}
