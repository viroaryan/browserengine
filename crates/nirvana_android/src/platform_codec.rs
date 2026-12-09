//! Android's own image decoder as the engine's last resort: HEIC/HEIF, DNG and any other
//! format `ImageDecoder` / `BitmapFactory` know but the engine's codecs don't.
//!
//! `ImageCodec.install()` (Kotlin) calls [`nativeInstall`] once on a Java thread, which
//! keeps the JavaVM and a global reference to the `ImageCodec` class: image decoding runs
//! on engine worker threads, where `FindClass` cannot see app classes.
#![allow(unsafe_code)]

use jni::objects::{GlobalRef, JClass, JIntArray, JObject, JValue};
use jni::{JNIEnv, JavaVM};
use nirvana_gfx::codec::Rgba8Image;
use std::sync::OnceLock;

struct Bridge {
    vm: JavaVM,
    class: GlobalRef,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_ImageCodec_nativeInstall(env: JNIEnv, class: JClass) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Ok(vm), Ok(class)) = (env.get_java_vm(), env.new_global_ref(class)) else { return };
        if BRIDGE.set(Bridge { vm, class }).is_ok() {
            nirvana_gfx::image::set_platform_decoder(decode);
        }
    }));
}

/// Calls `ImageCodec.decode(bytes, maxPixels)`, which returns `[w, h, argb...]` or null.
fn decode(bytes: &[u8], max_pixels: usize) -> Option<Rgba8Image> {
    let bridge = BRIDGE.get()?;
    let mut env = bridge.vm.attach_current_thread_as_daemon().ok()?;
    let result = env.with_local_frame(8, |env| -> jni::errors::Result<Option<Rgba8Image>> {
        let arr = env.byte_array_from_slice(bytes)?;
        let class: &JClass = bridge.class.as_obj().into();
        let max = i32::try_from(max_pixels).unwrap_or(i32::MAX);
        let out = env.call_static_method(class, "decode", "([BI)[I", &[JValue::Object(&JObject::from(arr)), JValue::Int(max)]);
        if env.exception_check()? {
            env.exception_clear()?;
            return Ok(None);
        }
        let out = out?.l()?;
        if out.is_null() {
            return Ok(None);
        }
        let ints = JIntArray::from(out);
        let len = env.get_array_length(&ints)? as usize;
        if len < 2 {
            return Ok(None);
        }
        let mut buf = vec![0i32; len];
        env.get_int_array_region(&ints, 0, &mut buf)?;
        let (w, h) = (buf[0].max(0) as u32, buf[1].max(0) as u32);
        let n = w as usize * h as usize;
        if n == 0 || len < n + 2 {
            return Ok(None);
        }
        let mut pixels = Vec::with_capacity(n * 4);
        for &argb in &buf[2..n + 2] {
            let v = argb as u32;
            pixels.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8, (v >> 24) as u8]);
        }
        Ok(Some(Rgba8Image { width: w, height: h, pixels }))
    });
    result.ok().flatten()
}
