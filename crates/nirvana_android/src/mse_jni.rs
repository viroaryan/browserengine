//! JNI for `com.nirvana.browser.engine.MseBridge`: the app's ExoPlayer reads the engine's
//! Media Source Extensions store (see `nirvana_core::media_source`) through these calls.
//! The store is process-wide and thread-safe, so they need no engine pointer and may be
//! called from the player's loader threads.
#![allow(unsafe_code)]

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass};
use jni::sys::{jdouble, jint, jlong, jstring};
use nirvana_core::media_source::{self as mse, Read};
use nirvana_media::streaming_resilience::{MseStreamBoundsValidator, MseSwitchStateRegistry};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, OnceLock};

/// `-2` from `nativeRead`: the page appended a different init segment (quality or codec
/// change); `nativeSwitchTime` gives where the new one starts.
const READ_SWITCH: jint = -2;
const READ_EOF: jint = -1;
const READ_WAIT: jint = 0;

static SWITCH_REGISTRY: OnceLock<Mutex<MseSwitchStateRegistry>> = OnceLock::new();

fn switch_registry() -> &'static Mutex<MseSwitchStateRegistry> {
    SWITCH_REGISTRY.get_or_init(|| Mutex::new(MseSwitchStateRegistry::new()))
}

thread_local! {
    static LAST_SWITCH_READER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Opens a reader for `track` of MediaSource `id` from `time` seconds. -1 while the page has
/// not appended a playable fragment there yet.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_MseBridge_nativeOpenReader(
    _env: JNIEnv,
    _class: JClass,
    id: jlong,
    track: jint,
    time: jdouble,
) -> jlong {
    catch_unwind(|| {
        let validator = MseStreamBoundsValidator::default();
        let Ok(params) = validator.validate_open_params(id, track, time) else {
            return -1;
        };
        let Some(reader_id) =
            mse::open_reader(params.source_id, params.track_index, params.start_time_secs)
        else {
            return -1;
        };
        if let Ok(mut reg) = switch_registry().lock() {
            reg.register_reader(reader_id);
        }
        reader_id as jlong
    })
    .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_MseBridge_nativeCloseReader(
    _env: JNIEnv,
    _class: JClass,
    reader: jlong,
) {
    let _ = catch_unwind(|| {
        if reader >= 0 {
            let rid = reader as u64;
            mse::close_reader(rid);
            if let Ok(mut reg) = switch_registry().lock() {
                reg.close_reader(rid);
            }
        }
    });
}

/// Copies up to `len` bytes into `buf[off..]`. Returns the count, 0 when the page hasn't
/// appended more yet, -1 at the end of the stream, -2 at a switch to a new init segment.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_MseBridge_nativeRead(
    env: JNIEnv,
    _class: JClass,
    reader: jlong,
    buf: JByteArray,
    off: jint,
    len: jint,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| {
        if len <= 0 || reader < 0 {
            return READ_WAIT;
        }
        let buf_len = env.get_array_length(&buf).unwrap_or(0).max(0) as usize;
        let validator = MseStreamBoundsValidator::default();
        let Ok(req) = validator.validate_read_request(reader, buf_len, i64::from(off), i64::from(len))
        else {
            return READ_EOF;
        };
        match mse::read(req.reader_id, req.span.len) {
            Read::Data(d) => {
                let bytes: Vec<i8> = d.iter().map(|&b| b as i8).collect();
                let safe_off = req.span.offset as jint;
                if env.set_byte_array_region(&buf, safe_off, &bytes).is_err() {
                    return READ_EOF;
                }
                bytes.len() as jint
            }
            Read::Wait => READ_WAIT,
            Read::Eof => READ_EOF,
            Read::Switch(t) => {
                if let Ok(mut reg) = switch_registry().lock() {
                    let _ = reg.record_switch(req.reader_id, t, None, None);
                }
                LAST_SWITCH_READER.with(|c| c.set(req.reader_id));
                READ_SWITCH
            }
        }
    }))
    .unwrap_or(READ_EOF)
}

/// Start time of the period that the last `-2` from `nativeRead` on this thread announced.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_MseBridge_nativeSwitchTime(_env: JNIEnv, _class: JClass) -> jdouble {
    // Like every export here, a panic must not unwind into Java (it would abort the app).
    catch_unwind(|| {
        let reader_id = LAST_SWITCH_READER.with(|c| c.get());
        switch_registry()
            .lock()
            .ok()
            .and_then(|mut reg| reg.consume_switch_time(reader_id).ok().flatten())
    })
    .ok()
    .flatten()
    .unwrap_or(f64::NAN)
}

/// `{"tracks":[{"mime":"video/mp4; codecs=..","ranges":[[s,e],..]}],"duration":d,"ended":b}`,
/// or null for an unknown id. `duration` is -1 when the page hasn't set one.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_MseBridge_nativeInfo(
    env: JNIEnv,
    _class: JClass,
    id: jlong,
) -> jstring {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(info) = mse::info(id.max(0) as u64) else { return std::ptr::null_mut() };
        let tracks: Vec<String> = info
            .tracks
            .iter()
            .map(|(mime, ranges)| {
                let r: Vec<String> = ranges.iter().map(|(a, b)| format!("[{a:.3},{b:.3}]")).collect();
                let m = mime.replace('\\', "\\\\").replace('"', "\\\"");
                format!(r#"{{"mime":"{m}","ranges":[{}]}}"#, r.join(","))
            })
            .collect();
        let duration = if info.duration.is_finite() { info.duration } else { -1.0 };
        let json = format!(r#"{{"tracks":[{}],"duration":{duration:.3},"ended":{}}}"#, tracks.join(","), info.ended);
        env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }))
    .unwrap_or(std::ptr::null_mut())
}
