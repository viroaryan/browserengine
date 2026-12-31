//! JNI for `com.nirvana.browser.engine.HistoryIndex`: the app's omnibox asks the engine's
//! full-text history and bookmark index ([`crate::omnibox_history`]) for suggestions.
//! The index is process-wide and locked, so these calls need no engine pointer.
#![allow(unsafe_code)]

use jni::JNIEnv;
use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jint, jlong, jstring};
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::omnibox_history as oh;

fn read(env: &mut JNIEnv, s: &JString) -> String {
    if s.is_null() {
        return String::new();
    }
    env.get_string(s).map(|v| v.into()).unwrap_or_default()
}

fn ms(v: jlong) -> u64 {
    v.max(0) as u64
}

/// Replaces the index with the app's stored history and bookmarks. Each payload holds one
/// item per line: `url \t title \t time_ms`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_HistoryIndex_nativeRebuild(
    mut env: JNIEnv,
    _class: JClass,
    history: JString,
    bookmarks: JString,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let h = oh::parse_items(&read(&mut env, &history));
        let b = oh::parse_items(&read(&mut env, &bookmarks));
        oh::rebuild(&h, &b);
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_HistoryIndex_nativeRecordVisit(
    mut env: JNIEnv,
    _class: JClass,
    url: JString,
    title: JString,
    typed: jboolean,
    now_ms: jlong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let u = read(&mut env, &url);
        let t = read(&mut env, &title);
        oh::record_visit(&u, &t, typed != 0, ms(now_ms));
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_HistoryIndex_nativeSetBookmark(
    mut env: JNIEnv,
    _class: JClass,
    url: JString,
    title: JString,
    on: jboolean,
    now_ms: jlong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let u = read(&mut env, &url);
        let t = read(&mut env, &title);
        oh::set_bookmark(&u, &t, on != 0, ms(now_ms));
    }));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_HistoryIndex_nativeClearHistory(
    _env: JNIEnv,
    _class: JClass,
) {
    let _ = catch_unwind(oh::clear_history);
}

/// Suggestions for `input` as a JSON array of `{"url","title","bookmark"}`; null on failure.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_HistoryIndex_nativeQuery(
    mut env: JNIEnv,
    _class: JClass,
    input: JString,
    limit: jint,
    now_ms: jlong,
) -> jstring {
    catch_unwind(AssertUnwindSafe(|| {
        let q = read(&mut env, &input);
        let json = oh::query_json(&q, limit.clamp(0, 64) as usize, ms(now_ms));
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}
