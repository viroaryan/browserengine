//! JNI for `com.nirvana.browser.engine.MseBridge`: the app's ExoPlayer reads the engine's
//! Media Source Extensions store (see `nirvana_core::media_source`) through these calls.
//! The store is process-wide and thread-safe, so they need no engine pointer and may be
//! called from the player's loader threads.
#![allow(unsafe_code)]

use jni::JNIEnv;
use jni::objects::{JByteArray, JClass};
use jni::sys::{jdouble, jint, jlong, jstring};
use nirvana_core::media_source::{self as mse, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// `-2` from `nativeRead`: the page appended a different init segment (quality or codec
/// change); `nativeSwitchTime` gives where the new one starts.
const READ_SWITCH: jint = -2;
const READ_EOF: jint = -1;
const READ_WAIT: jint = 0;

thread_local! {
    static LAST_SWITCH: std::cell::Cell<f64> = const { std::cell::Cell::new(f64::NAN) };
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
    catch_unwind(|| mse::open_reader(id.max(0) as u64, track.max(0) as usize, time.max(0.0)).map_or(-1, |r| r as jlong))
        .unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_MseBridge_nativeCloseReader(
    _env: JNIEnv,
    _class: JClass,
    reader: jlong,
) {
    let _ = catch_unwind(|| mse::close_reader(reader.max(0) as u64));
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
        if len <= 0 {
            return READ_WAIT;
        }
        match mse::read(reader.max(0) as u64, len as usize) {
            Read::Data(d) => {
                let bytes: Vec<i8> = d.iter().map(|&b| b as i8).collect();
                if env.set_byte_array_region(&buf, off, &bytes).is_err() {
                    return READ_EOF;
                }
                bytes.len() as jint
            }
            Read::Wait => READ_WAIT,
            Read::Eof => READ_EOF,
            Read::Switch(t) => {
                LAST_SWITCH.with(|c| c.set(t));
                READ_SWITCH
            }
        }
    }))
    .unwrap_or(READ_EOF)
}

/// Start time of the period that the last `-2` from `nativeRead` on this thread announced.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_MseBridge_nativeSwitchTime(_env: JNIEnv, _class: JClass) -> jdouble {
    LAST_SWITCH.with(|c| c.get())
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
