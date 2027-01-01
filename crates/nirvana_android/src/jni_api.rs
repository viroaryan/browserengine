//! JNI C-ABI bindings for Android Java / Kotlin integration.
//!
//! Engine handles are tab ids of the session-wide [`TabManager`]. Handle `0` is
//! accepted by every per-engine export and resolves to the active tab, which keeps
//! the original single-engine contract working. The tab exports live on the
//! `TabsBridgeKt` Kotlin file.
#![allow(unsafe_code)]

use crate::engine::{fetch_navigation_offline_safe, NavSnapshot, NirvanaEngine, PreparedNavigation};
use crate::tabs::{TabId, TabManager};
use jni::objects::{JByteBuffer, JClass, JString};
use jni::sys::{jboolean, jbyteArray, jfloat, jfloatArray, jint, jlong, jstring};
use jni::JNIEnv;
use std::panic::catch_unwind;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Process-wide tab session shared by every JNI entry point.
static MANAGER: OnceLock<Mutex<TabManager>> = OnceLock::new();

/// The session holds `Rc`-based engine state and is only ever touched while the
/// registry mutex is held, so the whole session can safely move between JNI threads.
unsafe impl Send for TabManager {}

/// Locks the process-wide tab session.
fn manager() -> MutexGuard<'static, TabManager> {
    MANAGER
        .get_or_init(|| Mutex::new(TabManager::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Extracts a printable message from a panic payload.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic".to_string()
    }
}

/// Runs `f` against the live engine of a tab handle (`0` = active tab).
///
/// A panic unwinding through a JNI export is caught here, counted on the tab, and turned
/// into `None`, so the UI thread survives and the tab reports itself crashed.
fn with_engine_mut<R>(handle: jlong, f: impl FnOnce(&mut NirvanaEngine) -> R) -> Option<R> {
    let mut guard = manager();
    let engine = guard.resolve_mut(handle as u64)?.engine.as_mut()?;
    match catch_unwind(std::panic::AssertUnwindSafe(|| f(engine))) {
        Ok(value) => Some(value),
        Err(payload) => {
            let reason = panic_text(payload.as_ref());
            log_android(&format!("engine panic recovered: {reason}"));
            engine.record_jni_panic(&format!("panic in JNI entry: {reason}"));
            None
        }
    }
}

/// Runs `f` against the live engine of a tab handle (`0` = active tab).
fn with_engine<R>(handle: jlong, f: impl FnOnce(&NirvanaEngine) -> R) -> Option<R> {
    let guard = manager();
    let engine = guard.resolve(handle as u64)?.engine.as_ref()?;
    catch_unwind(std::panic::AssertUnwindSafe(|| f(engine))).ok()
}

/// Creates a new tab with a private engine and returns its tab id as the engine handle.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCreate(
    _env: JNIEnv,
    _class: JClass,
    width: jint,
    height: jint,
) -> jlong {
    prewarm_engine_once();
    let result = catch_unwind(|| {
        let w = width.max(1) as u32;
        let h = height.max(1) as u32;
        manager().create_tab(false, w, h) as jlong
    });
    result.unwrap_or(0)
}

/// The first page a process styles pays for one-time setup (system fonts, the user-agent
/// stylesheet, shaping caches), about a third of a second on a desktop CPU. A throwaway
/// engine renders a tiny page on a background thread as soon as the first tab exists, so
/// that work overlaps the first page's network fetch instead of following it.
fn prewarm_engine_once() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("nirvana-prewarm".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let _ = std::panic::catch_unwind(|| {
                    let mut engine = NirvanaEngine::new(64, 64);
                    engine.load_html(
                        "<!doctype html><p style='font:16px sans-serif'>Aa \u{928}\u{92e}\u{938}\u{94d}\u{924}\u{947} \u{4f60}\u{597d}</p>",
                        None,
                    );
                    engine.render();
                });
            });
    });
}

/// Closes the tab behind an engine handle and reclaims its engine memory.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDestroy(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        if engine_ptr != 0 {
            manager().close_tab(engine_ptr as TabId);
        }
    });
}

/// Loads an HTML string and optional CSS stylesheet into the engine.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeLoadHtml(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    html: JString,
    css: JString,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let html_str: String = match env.get_string(&html) {
            Ok(s) => s.into(),
            Err(_) => return,
        };

        let css_str: Option<String> = if css.is_null() {
            None
        } else {
            env.get_string(&css).ok().map(|s| s.into())
        };

        let _ = with_engine_mut(engine_ptr, |engine| {
            engine.load_html(&html_str, css_str.as_deref());
        });
    }));
}

/// Resizes the engine's viewport dimensions.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeResize(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    width: jint,
    height: jint,
) {
    let _ = catch_unwind(|| {
        let w = width.max(1) as u32;
        let h = height.max(1) as u32;
        let _ = with_engine_mut(engine_ptr, |engine| engine.resize(w, h));
        manager().set_viewport(w, h);
    });
}

/// Updates the scale factor (e.g. mobile DPR / display density).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSetScale(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    scale: jfloat,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| engine.set_scale_factor(scale));
        manager().set_scale(scale);
    });
}

/// Returns the current scale factor.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetScale(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jfloat {
    catch_unwind(|| with_engine(engine_ptr, |engine| engine.scale_factor() as jfloat).unwrap_or(1.0))
        .unwrap_or(1.0)
}

/// Executes the layout and rasterization pass.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeRender(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::render_guarded);
    });
}

/// Returns the width of the engine framebuffer in pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetWidth(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jint {
    let result = catch_unwind(|| {
        with_engine(engine_ptr, |engine| engine.dimensions().0 as jint).unwrap_or(0)
    });
    result.unwrap_or(0)
}

/// Returns the height of the engine framebuffer in pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetHeight(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jint {
    let result = catch_unwind(|| {
        with_engine(engine_ptr, |engine| engine.dimensions().1 as jint).unwrap_or(0)
    });
    result.unwrap_or(0)
}

/// Copies the 32-bit RGBA pixel buffer into a Java `byte[]`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetPixels(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jbyteArray {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut guard = manager();
        let Some(tab) = guard.resolve_mut(engine_ptr as u64) else {
            return std::ptr::null_mut();
        };
        let Some(engine) = tab.engine.as_mut() else {
            return std::ptr::null_mut();
        };
        engine.ensure_framebuffer();
        match env.byte_array_from_slice(engine.pixels()) {
            Ok(arr) => arr.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Prints the current page to PDF bytes, or `null` when it cannot be printed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeExportPdf(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jbyteArray {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine(engine_ptr, |engine| engine.export_pdf()) {
            Some(Ok(bytes)) => env.byte_array_from_slice(&bytes).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut()),
            _ => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Copies the 32-bit RGBA pixel buffer directly into a direct `java.nio.ByteBuffer`.
/// Avoids Java heap allocations. Returns 0 on success, negative error code on failure.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCopyPixelsToBuffer(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    byte_buffer: JByteBuffer,
) -> jint {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let target_ptr = match env.get_direct_buffer_address(&byte_buffer) {
            Ok(ptr) if !ptr.is_null() => ptr,
            _ => return -2,
        };
        let capacity = match env.get_direct_buffer_capacity(&byte_buffer) {
            Ok(cap) => cap,
            Err(_) => return -3,
        };

        let mut guard = manager();
        let Some(tab) = guard.resolve_mut(engine_ptr as u64) else {
            return -1;
        };
        let Some(engine) = tab.engine.as_mut() else {
            return -1;
        };
        engine.ensure_framebuffer();

        let pixels = engine.pixels();
        if capacity < pixels.len() {
            return -4;
        }

        unsafe {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), target_ptr, pixels.len());
        }
        0
    }));
    result.unwrap_or(-5)
}

#[cfg(target_os = "android")]
#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_fromSurface(env: *mut std::ffi::c_void, surface: jni::sys::jobject) -> *mut std::ffi::c_void;
    fn ANativeWindow_release(window: *mut std::ffi::c_void);
    fn ANativeWindow_setBuffersGeometry(window: *mut std::ffi::c_void, width: i32, height: i32, format: i32) -> i32;
    fn ANativeWindow_lock(window: *mut std::ffi::c_void, out_buffer: *mut NativeWindowBuffer, in_out_dirty: *mut std::ffi::c_void) -> i32;
    fn ANativeWindow_unlockAndPost(window: *mut std::ffi::c_void) -> i32;
}

/// `ANativeWindow_Buffer` from `<android/native_window.h>`.
#[cfg(target_os = "android")]
#[repr(C)]
struct NativeWindowBuffer {
    width: i32,
    height: i32,
    stride: i32,
    format: i32,
    bits: *mut std::ffi::c_void,
    reserved: [u32; 6],
}

/// Copies the engine's current frame straight into an `android.view.Surface` (one memcpy,
/// no Bitmap, no Canvas, no GPU upload). Scrolling keeps that frame current by shifting it
/// and painting only the new rows, so this is the whole cost of showing a scroll frame.
/// Returns false when the surface cannot be locked (the caller falls back to a Canvas).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativePresentToSurface(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    surface: jni::objects::JObject,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        if surface.is_null() {
            return 0;
        }
        #[cfg(target_os = "android")]
        {
            const WINDOW_FORMAT_RGBA_8888: i32 = 1;
            // SAFETY: `env` and `surface` are live JNI references for this call.
            let win = unsafe { ANativeWindow_fromSurface(env.get_raw().cast(), surface.as_raw()) };
            if win.is_null() {
                return 0;
            }
            let ok = with_engine_mut(engine_ptr, |engine| {
                engine.ensure_framebuffer();
                let (w, h) = engine.dimensions();
                let (w, h) = (w as i32, h as i32);
                let pixels = engine.pixels();
                if w <= 0 || h <= 0 || pixels.len() < (w * h * 4) as usize {
                    return false;
                }
                // SAFETY: `win` is a window acquired above and released below; the buffer is
                // only written between a successful lock and the matching unlockAndPost.
                unsafe {
                    if ANativeWindow_setBuffersGeometry(win, w, h, WINDOW_FORMAT_RGBA_8888) != 0 {
                        return false;
                    }
                    let mut buf = std::mem::zeroed::<NativeWindowBuffer>();
                    if ANativeWindow_lock(win, &mut buf, std::ptr::null_mut()) != 0 || buf.bits.is_null() {
                        return false;
                    }
                    let ok = buf.width >= w && buf.height >= h && buf.format == WINDOW_FORMAT_RGBA_8888;
                    if ok {
                        let stride_bytes = buf.stride as usize * 4;
                        let dst = std::slice::from_raw_parts_mut(buf.bits.cast::<u8>(), stride_bytes * buf.height as usize);
                        let _ = crate::surface::blit_rgba_to_buffer(pixels, w as usize, h as usize, dst, stride_bytes);
                    }
                    ANativeWindow_unlockAndPost(win);
                    ok
                }
            })
            .unwrap_or(false);
            // SAFETY: balances ANativeWindow_fromSurface above.
            unsafe { ANativeWindow_release(win) };
            jboolean::from(ok)
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (env, engine_ptr);
            0
        }
    }));
    result.unwrap_or(0)
}

/// Attaches an Android `android.view.Surface` to the engine's Vulkan swapchain for direct
/// zero-readback GPU presentation. Returns `true` when active, `false` to use CPU/Canvas fallback.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeAttachVulkanSurface(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    surface: jni::objects::JObject,
    width: jint,
    height: jint,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        if surface.is_null() {
            return 0;
        }
        #[cfg(target_os = "android")]
        {
            let win = unsafe { ANativeWindow_fromSurface(env.get_raw().cast(), surface.as_raw()) };
            if win.is_null() {
                return 0;
            }
            let ok = with_engine_mut(engine_ptr, |engine| {
                engine.attach_android_surface(win as usize, width.max(1) as u32, height.max(1) as u32)
            })
            .unwrap_or(false);
            jboolean::from(ok)
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (env, engine_ptr, surface, width, height);
            0
        }
    }));
    result.unwrap_or(0)
}

/// Detaches any active Vulkan swapchain/surface cleanly before `SurfaceHolder.surfaceDestroyed`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDetachVulkanSurface(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| engine.detach_surface());
    });
}

/// Paints the current display list on GPU and presents straight to the attached Vulkan surface.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativePresentSurface(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    let result = catch_unwind(|| {
        let ok = with_engine_mut(engine_ptr, |engine| engine.present_surface()).unwrap_or(false);
        jboolean::from(ok)
    });
    result.unwrap_or(0)
}

/// Scrolls the engine by the given delta (dx, dy).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeScrollBy(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    dx: jfloat,
    dy: jfloat,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| engine.scroll_by(dx, dy));
    });
}

/// Starts a touch gesture at screen point (x, y): the scrolls that follow move the scroll
/// container under that point (a carousel, a chat pane, a list in a popup) or the page.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeBeginScrollGesture(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| engine.begin_scroll_gesture(x, y));
    });
}

/// Sets the absolute scroll offset of the engine to (x, y).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeScrollTo(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| engine.scroll_to(x, y));
    });
}

/// Returns the current horizontal scroll offset in pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetScrollX(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jfloat {
    let result =
        catch_unwind(|| with_engine(engine_ptr, |engine| engine.scroll_offset().0).unwrap_or(0.0));
    result.unwrap_or(0.0)
}

/// Returns the current vertical scroll offset in pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetScrollY(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jfloat {
    let result =
        catch_unwind(|| with_engine(engine_ptr, |engine| engine.scroll_offset().1).unwrap_or(0.0));
    result.unwrap_or(0.0)
}

/// Returns the maximum horizontal scroll offset in pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetMaxScrollX(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jfloat {
    let result =
        catch_unwind(|| with_engine(engine_ptr, |engine| engine.max_scroll().0).unwrap_or(0.0));
    result.unwrap_or(0.0)
}

/// Returns the maximum vertical scroll offset in pixels.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetMaxScrollY(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jfloat {
    let result =
        catch_unwind(|| with_engine(engine_ptr, |engine| engine.max_scroll().1).unwrap_or(0.0));
    result.unwrap_or(0.0)
}

/// Hit-tests a point on screen. Returns a JSON string describing the target,
/// or an empty string if no target was hit.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeHitTest(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let json = match with_engine(engine_ptr, |engine| engine.hit_test(x, y)).flatten() {
            Some(hit) => {
                let tag = escape_json(&hit.tag);
                let href = hit.href.as_deref().map(escape_json);
                let text = hit.text.as_deref().map(escape_json);
                format!(
                    r#"{{"tag":"{}","href":{},"text":{}}}"#,
                    tag,
                    href.map(|h| format!("\"{}\"", h))
                        .unwrap_or_else(|| "null".to_string()),
                    text.map(|t| format!("\"{}\"", t))
                        .unwrap_or_else(|| "null".to_string()),
                )
            }
            None => String::new(),
        };

        match env.new_string(json) {
            Ok(js) => js.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
fn log_android(msg: &str) {
    use std::ffi::CString;
    unsafe extern "C" {
        fn __android_log_print(
            prio: std::os::raw::c_int,
            tag: *const std::os::raw::c_char,
            fmt: *const std::os::raw::c_char,
            ...
        ) -> std::os::raw::c_int;
    }
    let tag = CString::new("NirvanaEngine").unwrap_or_default();
    let fmt = CString::new("%s").unwrap_or_default();
    let message = CString::new(msg).unwrap_or_default();
    unsafe {
        __android_log_print(6, tag.as_ptr(), fmt.as_ptr(), message.as_ptr());
    }
}

#[cfg(not(target_os = "android"))]
fn log_android(msg: &str) {
    eprintln!("[NirvanaEngine] {msg}");
}

/// Navigates the engine to a given URL string. Returns true (1) on success, false (0) on failure.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeNavigate(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    url: JString,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let url_str: String = match env.get_string(&url) {
            Ok(s) => s.into(),
            Err(_) => return 0,
        };
        log_android(&format!("nativeNavigate starting for: {}", crate::engine::log_host(&url_str)));
        let mut guard = manager();
        let active = guard.active_id();
        let Some(tab) = guard.resolve_mut(engine_ptr as u64) else {
            return 0;
        };
        let Some(engine) = tab.engine.as_mut() else {
            return 0;
        };
let committed = match engine.navigate(&url_str) {
            Ok(()) => {
                log_android(&format!("nativeNavigate SUCCESS for: {}", crate::engine::log_host(&url_str)));
                tab.commit_navigation();
                if active != Some(tab.id)
                    && let Some(engine) = tab.engine.as_mut()
                {
                    engine.release_framebuffer();
                }
                1
            }
            Err(e) => {
                log_android(&format!("nativeNavigate ERROR for {}: {e}", crate::engine::log_host(&url_str)));
                0
            }
        };
        if committed == 1 {
            // Saves a sign-in the page just made, even if the app is killed later.
            let _ = guard.flush_profile();
        }
        committed
    }));
    match result {
        Ok(code) => code,
        Err(panic) => {
            let msg = if let Some(s) = panic.downcast_ref::<&str>() {
                s.to_string()
            } else if let Some(s) = panic.downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic".to_string()
            };
            log_android(&format!("PANIC in nativeNavigate: {msg}"));
            0
        }
    }
}

/// Returns the last navigation error string, or null if no error occurred.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetLastError(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let last_error = with_engine(engine_ptr, |engine| engine.last_nav_error.clone()).flatten();
        match last_error.as_deref() {
            Some(err) => match env.new_string(err) {
                Ok(js) => js.into_raw(),
                Err(e) => {
                    log_android(&format!("nativeGetLastError new_string error: {e}"));
                    std::ptr::null_mut()
                }
            },
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Returns the current loaded document URL string, or null if no document is loaded.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetCurrentUrl(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let current = with_engine(engine_ptr, |engine| engine.current_url().map(str::to_string))
            .flatten();
        match current {
            Some(u) => match env.new_string(u) {
                Ok(js) => js.into_raw(),
                Err(_) => std::ptr::null_mut(),
            },
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Handles a click/touch tap at screen coordinates, returning target JSON and managing input focus.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeHandleClick(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let clicked = with_engine_mut(engine_ptr, |engine| {
            engine.handle_click(x, y).map(|hit| {
                let new_tab = hit.href.is_some() && engine.link_opens_new_tab(hit.node_id);
                (hit, new_tab)
            })
        });
        let json = match clicked.flatten() {
            Some((hit, new_tab)) => {
                let tag = escape_json(&hit.tag);
                let href = hit.href.as_deref().map(escape_json);
                let text = hit.text.as_deref().map(escape_json);
                format!(
                    r#"{{"tag":"{}","href":{},"text":{},"new_tab":{}}}"#,
                    tag,
                    href.map(|h| format!("\"{}\"", h))
                        .unwrap_or_else(|| "null".to_string()),
                    text.map(|t| format!("\"{}\"", t))
                        .unwrap_or_else(|| "null".to_string()),
                    new_tab,
                )
            }
            None => String::new(),
        };

        match env.new_string(json) {
            Ok(js) => js.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Returns true (1) if an `<input>` or `<textarea>` element currently has focus.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeIsInputFocused(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    let result = catch_unwind(|| {
        if with_engine(engine_ptr, NirvanaEngine::is_input_focused).unwrap_or(false) {
            1
        } else {
            0
        }
    });
    result.unwrap_or(0)
}

/// Inserts text into the currently focused form element.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeInsertText(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    text: JString,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text_str: String = match env.get_string(&text) {
            Ok(s) => s.into(),
            Err(_) => return,
        };
        let _ = with_engine_mut(engine_ptr, |engine| engine.insert_text(&text_str));
    }));
}

/// The keyboard's word in progress replaces the one composed so far.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSetComposingText(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    text: JString,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text_str: String = match env.get_string(&text) {
            Ok(s) => s.into(),
            Err(_) => return,
        };
        let _ = with_engine_mut(engine_ptr, |engine| engine.set_composing_text(&text_str));
    }));
}

/// Text the keyboard commits: replaces and ends the word in progress, or is typed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCommitText(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    text: JString,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text_str: String = match env.get_string(&text) {
            Ok(s) => s.into(),
            Err(_) => return,
        };
        let _ = with_engine_mut(engine_ptr, |engine| engine.commit_text(&text_str));
    }));
}

/// Ends the keyboard's word in progress where it stands.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFinishComposingText(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::finish_composing_text);
    }));
}

/// The focused field's `<datalist>` suggestions for what is typed, as JSON, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDatalistSuggestions(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine(engine_ptr, NirvanaEngine::datalist_suggestions).flatten() {
            Some(t) => match env.new_string(t) {
                Ok(js) => js.into_raw(),
                Err(_) => std::ptr::null_mut(),
            },
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Fills the focused field with the `<datalist>` suggestion the user picked.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeChooseDatalistSuggestion(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    value: JString,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(v) = env.get_string(&value) else { return false };
        let v: String = v.into();
        with_engine_mut(engine_ptr, |engine| engine.choose_datalist_suggestion(&v)).unwrap_or(false)
    }));
    jboolean::from(result.unwrap_or(false))
}

/// The file the last navigation turned out to be (JSON `{"url","filename","mime","size"}`),
/// once, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeDownloadOffer(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine_mut(engine_ptr, NirvanaEngine::take_download_offer).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The keyboard's Next (`forward`) or Previous key: focuses the adjacent field of the
/// form. Returns 1 when it moved.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFocusAdjacentField(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    forward: jboolean,
) -> jboolean {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.focus_adjacent_field(forward != 0)).map_or(0, u8::from)
    }))
    .unwrap_or(0)
}

/// Long press on text: selects the word at the screen point. Returns 1 when it did.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSelectWordAt(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) -> jboolean {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.select_word_at(x, y)).map_or(0, u8::from)
    }))
    .unwrap_or(0)
}

/// Drags the selection's start (or end) handle to the screen point.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDragSelectionHandle(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    start: jboolean,
    x: jfloat,
    y: jfloat,
) -> jboolean {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.drag_selection_handle(start != 0, x, y)).map_or(0, u8::from)
    }))
    .unwrap_or(0)
}

/// Select all: the page's whole text.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSelectAllText(_env: JNIEnv, _class: JClass, engine_ptr: jlong) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| with_engine_mut(engine_ptr, NirvanaEngine::select_all_text)));
}

/// Ends the user's text selection.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeClearTextSelection(_env: JNIEnv, _class: JClass, engine_ptr: jlong) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| with_engine_mut(engine_ptr, NirvanaEngine::clear_text_selection)));
}

/// The selected text as a reader sees it, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSelectedText(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(text) = with_engine(engine_ptr, NirvanaEngine::selected_text).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Where the selection handles go (JSON, screen px), or null with no selection.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSelectionHandles(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine(engine_ptr, NirvanaEngine::selection_handles).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The picture under the screen point, as a whole address, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeImageAddressAt(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(address) = with_engine(engine_ptr, |engine| engine.image_address_at(x, y)).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(address).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// "Save image": offers the picture for saving (taken with `nativeTakeScriptDownload`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSaveImage(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    address: JString,
) -> jboolean {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(a) = env.get_string(&address) else { return 0 };
        let a: String = a.into();
        with_engine_mut(engine_ptr, |engine| engine.save_image(&a)).map_or(0, u8::from)
    }))
    .unwrap_or(0)
}

/// A two-finger pinch starts at the focal point, the fingers `span` px apart. Returns 1
/// when the page lets the user zoom.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeBeginPinch(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
    span: jfloat,
) -> jboolean {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.begin_pinch(x, y, span)).map_or(0, u8::from)
    }))
    .unwrap_or(0)
}

/// The pinch moves: returns the new pinch zoom.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeUpdatePinch(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
    span: jfloat,
) -> jfloat {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| {
            engine.update_pinch(x, y, span);
            engine.pinch_scale()
        })
        .unwrap_or(1.0)
    }))
    .unwrap_or(1.0)
}

/// The pinch ends.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeEndPinch(_env: JNIEnv, _class: JClass, engine_ptr: jlong) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| with_engine_mut(engine_ptr, NirvanaEngine::end_pinch)));
}

/// Double tap zoom at the point. Returns 1 when the zoom changed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDoubleTapZoom(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) -> jboolean {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.double_tap_zoom(x, y)).map_or(0, u8::from)
    }))
    .unwrap_or(0)
}

/// Whether a double tap zooms on this page (desktop pages), and the pinch zoom now:
/// the zoom, negated when double tap does not zoom.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeZoomState(_env: JNIEnv, _class: JClass, engine_ptr: jlong) -> jfloat {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine(engine_ptr, |engine| if engine.double_tap_zooms() { engine.pinch_scale() } else { -engine.pinch_scale() }).unwrap_or(-1.0)
    }))
    .unwrap_or(-1.0)
}

/// A long press on a text field: focuses it and selects the word there. The edit
/// menu's JSON, or null when the point is not on a field that takes typing.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldLongPress(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(text) = with_engine_mut(engine_ptr, |engine| engine.field_long_press(x, y)).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The focused field's edit menu JSON (`box`, `selected`, `copy`), or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldMenu(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(text) = with_engine_mut(engine_ptr, |engine| engine.field_menu()).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Select all in the focused field; the edit menu's JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldSelectAll(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(text) = with_engine_mut(engine_ptr, |engine| engine.field_select_all()).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The focused field's selected text (never a password's), or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldSelectedText(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(text) = with_engine_mut(engine_ptr, |engine| engine.field_selected_text()).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Cut in the focused field: the text that left it, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldCut(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(text) = with_engine_mut(engine_ptr, |engine| engine.field_cut()).flatten() else {
            return std::ptr::null_mut();
        };
        env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Paste `text` into the focused field, over its selection.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldPaste(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    text: JString,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(t) = env.get_string(&text) else { return };
        let t: String = t.into();
        with_engine_mut(engine_ptr, |engine| engine.field_paste(&t));
    }));
}

/// The keyboard sets the focused field's selection (`start == end` is the caret).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldSetSelection(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    start: jint,
    end: jint,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.set_selection(start.max(0) as usize, end.max(0) as usize))
    }));
}

/// The focused field's selection as `start * 2^32 + end` (characters), or -1.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFieldSelectionRange(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jlong {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine(engine_ptr, |engine| engine.field_selection())
            .flatten()
            .map_or(-1, |(_, a, b)| ((a as i64) << 32) | (b as i64 & 0xffff_ffff))
    }))
    .unwrap_or(-1)
}

/// Back or forward: the next page that loads opens scrolled to `(x, y)` (the same units as the scroll offset).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeRestoreScrollOnNextLoad(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.restore_scroll_on_next_load(x, y))
    }));
}

/// A file the page asked to save (`<a download>`), once, as JSON, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeScriptDownload(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine_mut(engine_ptr, NirvanaEngine::take_script_download).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The bytes of the `blob:`/`data:` file `nativeTakeScriptDownload` returned last, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeScriptDownloadBytes(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jbyteArray {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(bytes) = with_engine_mut(engine_ptr, NirvanaEngine::take_script_download_bytes).flatten() else {
            return std::ptr::null_mut();
        };
        env.byte_array_from_slice(&bytes).map(|a| a.into_raw()).unwrap_or(std::ptr::null_mut())
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The caret's position in the focused field, in characters, or -1.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFocusedCaret(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jint {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine(engine_ptr, NirvanaEngine::focused_caret)
            .flatten()
            .and_then(|c| jint::try_from(c).ok())
            .unwrap_or(-1)
    }));
    result.unwrap_or(-1)
}

/// Deletes the character before the caret in the currently focused form element.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDeleteBackward(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::delete_backward);
    });
}

/// Returns the current text content of the focused element.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetFocusedText(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine(engine_ptr, NirvanaEngine::focused_text).flatten() {
            Some(t) => match env.new_string(t) {
                Ok(js) => js.into_raw(),
                Err(_) => std::ptr::null_mut(),
            },
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// What the focused text field asks of the on-screen keyboard, as JSON, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFocusedInputInfo(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine(engine_ptr, NirvanaEngine::focused_input_info).flatten() {
            Some(t) => match env.new_string(t) {
                Ok(js) => js.into_raw(),
                Err(_) => std::ptr::null_mut(),
            },
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The keyboard's Enter key in the focused field; true when it submitted a form.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativePressEnter(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, NirvanaEngine::press_enter).unwrap_or(false)
    }));
    jboolean::from(result.unwrap_or(false))
}

/// Returns the screen bounds [x, y, width, height] of the currently focused element.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetFocusedBounds(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jfloatArray {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine(engine_ptr, NirvanaEngine::focused_bounds).flatten() {
            Some(rect) => {
                let region = [rect.x(), rect.y(), rect.width(), rect.height()];
                match env.new_float_array(4) {
                    Ok(arr) => {
                        let _ = env.set_float_array_region(&arr, 0, &region);
                        arr.into_raw()
                    }
                    Err(_) => std::ptr::null_mut(),
                }
            }
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Removes focus from currently focused element.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeBlur(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::blur);
    });
}

/// Evaluates a JavaScript script in the engine's active runtime.
/// Returns the evaluation result as a string, or null on error / empty.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeEvaluateJs(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    script: JString,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(script_str) = env.get_string(&script) else {
            return std::ptr::null_mut();
        };
        let script_cow = script_str.to_string_lossy();
        match with_engine_mut(engine_ptr, |engine| engine.evaluate_js(&script_cow))
            .unwrap_or_else(|| Err("no engine".to_string()))
        {
            Ok(val) => match env.new_string(val) {
                Ok(s) => s.into_raw(),
                Err(_) => std::ptr::null_mut(),
            },
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Steps the active JS event loop timers by `delta_ms` and fires callbacks.
/// Returns the number of fired timers.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeStepTimers(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    delta_ms: jlong,
) -> jint {
    let result = catch_unwind(|| {
        let delta = delta_ms.max(0) as u64;
        with_engine_mut(engine_ptr, |engine| engine.step_timers(delta) as jint).unwrap_or(0)
    });
    result.unwrap_or(0)
}

/// Builds the script realm a paint-first commit left for after its first frame (see
/// `NirvanaEngine::prepare_pending_realm`). Returns whether one was built.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativePrepareDeferredRealm(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    catch_unwind(|| {
        with_engine_mut(engine_ptr, |engine| jboolean::from(engine.prepare_pending_realm())).unwrap_or(0)
    })
    .unwrap_or(0)
}

/// A navigation the page's scripts asked for (`location.href = ...`) since the last
/// call, as an absolute URL, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeScriptNavigation(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let next = with_engine_mut(engine_ptr, |engine| engine.take_script_navigation()).flatten();
        match next.and_then(|u| env.new_string(u).ok()) {
            Some(s) => s.into_raw(),
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// URLs the page opened with `window.open` during a tap since the last call, one per
/// line, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeNewTabRequests(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let urls = with_engine(engine_ptr, |engine| engine.take_new_tab_requests()).unwrap_or_default();
        if urls.is_empty() {
            return std::ptr::null_mut();
        }
        match env.new_string(urls.join("\n")) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Wake lock change since the last call: 1 keep the screen on, 0 let it sleep, -1 none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeWakeLockChange(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jint {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine_mut(engine_ptr, |engine| engine.take_wake_lock_change()).flatten() {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        }
    }));
    result.unwrap_or(-1)
}

/// Whether the page called `window.close()` since the last call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeCloseRequest(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.take_close_request()).unwrap_or(false)
    }));
    jboolean::from(result.unwrap_or(false))
}

/// The URL the page moved to in place (`history.pushState`, a fragment) since the last
/// call, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeUrlChange(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(url) = with_engine_mut(engine_ptr, |engine| engine.take_url_change()).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(url) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Moves `delta` entries through the page's own session history; false when there is
/// none, so the app moves a whole page instead.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeHistoryStep(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    delta: jint,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.history_step(delta)).unwrap_or(false)
    }));
    jboolean::from(result.unwrap_or(false))
}

/// Whether the page called `window.print()` since the last call.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakePrintRequest(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.take_print_request()).unwrap_or(false)
    }));
    jboolean::from(result.unwrap_or(false))
}

/// Whether the page entered (1) or left (0) fullscreen since the last call; -1 for neither.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeFullscreenChange(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jint {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine_mut(engine_ptr, |engine| engine.take_fullscreen_change()).flatten() {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        }
    }));
    result.unwrap_or(-1)
}

/// The orientation a fullscreen page locked the screen to ("" to unlock), or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeOrientationRequest(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(o) = with_engine_mut(engine_ptr, |engine| engine.take_orientation_request()).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(o) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Leaves fullscreen (Back pressed). Returns whether the page was fullscreen.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeExitFullscreen(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.exit_fullscreen()).unwrap_or(false)
    }));
    jboolean::from(result.unwrap_or(false))
}

/// Text the page copied (clipboard API, copy/cut command) since the last call, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeClipboardWrite(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(text) = with_engine_mut(engine_ptr, |engine| engine.take_clipboard_write()).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(text) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The page's `navigator.share()` request since the last call, as JSON, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeShareRequest(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine_mut(engine_ptr, |engine| engine.take_share_request()).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The picker a date, time or colour input asks for after a tap, as JSON, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeValuePicker(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine_mut(engine_ptr, |engine| engine.take_value_picker()).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// The user's pick in the date, time or colour picker ("" clears the field).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeChoosePickerValue(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    value: JString,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(v) = env.get_string(&value) else { return false };
        let v: String = v.into();
        with_engine_mut(engine_ptr, |engine| engine.choose_picker_value(&v)).unwrap_or(false)
    }));
    jboolean::from(result.unwrap_or(false))
}

/// Closes the date, time or colour picker without a pick.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCancelValuePicker(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.cancel_value_picker());
    }));
}

/// The file chooser an `<input type=file>` asks for after a tap, as JSON, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeFileChooser(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine_mut(engine_ptr, |engine| engine.take_file_chooser()).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// One file the user chose: its display name, MIME type, last-modified time (ms since
/// the epoch) and bytes.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeAddChosenFile(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    name: JString,
    mime: JString,
    last_modified: jni::sys::jdouble,
    bytes: jni::objects::JByteArray,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let name: String = env.get_string(&name).map(Into::into).unwrap_or_default();
        let mime: String = env.get_string(&mime).map(Into::into).unwrap_or_default();
        let Ok(data) = env.convert_byte_array(&bytes) else { return };
        with_engine_mut(engine_ptr, |engine| engine.add_chosen_file(&name, &mime, last_modified, data));
    }));
}

/// The file chooser closed (cancelled, or with the files added).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFinishFileChoice(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    cancelled: jboolean,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.finish_file_choice(cancelled != 0));
    }));
}

/// A finger that went down at (down_x, down_y) started dragging; now at (x, y). Returns
/// 0 (the page ignores drags), 1 (it follows, the app scrolls) or 2 (it takes the gesture).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDragStart(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    down_x: jfloat,
    down_y: jfloat,
    x: jfloat,
    y: jfloat,
) -> jint {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.drag_start(down_x, down_y, x, y)).unwrap_or(0)
    }));
    result.unwrap_or(0)
}

/// The dragging finger moved to (x, y). Returns true when the page owns the gesture.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDragMove(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.drag_move(x, y)).unwrap_or(false) as jboolean
    }));
    result.unwrap_or(0)
}

/// The dragging finger lifted at (x, y), or the gesture was cancelled.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDragEnd(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    x: jfloat,
    y: jfloat,
    cancelled: jboolean,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.drag_end(x, y, cancelled != 0));
    }));
}

/// The picker for a `<select>` the user just tapped, as JSON, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeTakeSelectPicker(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine_mut(engine_ptr, |engine| engine.take_select_picker()).flatten() else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Applies the user's pick from the select picker: option indices joined by commas
/// (empty for none). Returns true when the selection changed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeChooseSelectOptions(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    chosen: JString,
) -> jboolean {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text: String = match env.get_string(&chosen) {
            Ok(s) => s.into(),
            Err(_) => return 0,
        };
        let indices: Vec<usize> = text.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        let changed = with_engine_mut(engine_ptr, |engine| engine.choose_select_options(&indices)).unwrap_or(false);
        changed as jboolean
    }));
    result.unwrap_or(0)
}

/// Closes the select picker without a pick.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCancelSelectPicker(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.cancel_select_picker());
    }));
}

/// Follows the system's light/dark theme for `prefers-color-scheme`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSetPrefersDark(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    dark: jni::sys::jboolean,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| engine.set_prefers_dark(dark != 0));
    });
}

/// The `Cookie` header for a request to `url`, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCookieHeader(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    url: JString,
) -> jstring {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(u) = env.get_string(&url) else { return std::ptr::null_mut() };
        let u = u.to_string_lossy().into_owned();
        match with_engine(engine_ptr, |engine| engine.cookie_header(&u)).flatten() {
            Some(c) => env.new_string(c).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
            None => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Clears all cookies stored in the engine's sovereign CookieJar.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeClearCookies(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::clear_cookies);
        let _ = manager().flush_profile();
    });
}

/// Clears all local and session Web Storage across all origins.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeClearStorage(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::clear_storage);
        let _ = manager().flush_profile();
    });
}

/// Clears the decoded image cache in the engine.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeClearImageCache(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::clear_image_cache);
    });
}

/// Retrieves high-resolution timing metrics for the most recent render frame.
/// Returns float array: [parse_ms, style_ms, layout_ms, raster_ms, total_ms].
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetFrameMetrics(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jfloatArray {
    let result = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(m) = with_engine(engine_ptr, NirvanaEngine::frame_metrics) else {
            return std::ptr::null_mut();
        };
        let metrics = [
            m.parse_time_ms,
            m.style_time_ms,
            m.layout_time_ms,
            m.raster_time_ms,
            m.total_frame_time_ms,
        ];
        match env.new_float_array(5) {
            Ok(arr) => {
                let _ = env.set_float_array_region(&arr, 0, &metrics);
                arr.into_raw()
            }
            Err(_) => std::ptr::null_mut(),
        }
    }));
    result.unwrap_or(std::ptr::null_mut())
}

/// Returns the total count of blocked ad and tracker requests.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetBlockedCount(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jlong {
    let result = catch_unwind(|| {
        with_engine(engine_ptr, |engine| engine.blocked_requests_count() as jlong).unwrap_or(0)
    });
    result.unwrap_or(0)
}

/// Enables or disables sovereign ad blocking.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSetAdBlockEnabled(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    enabled: jboolean,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| engine.set_adblock_enabled(enabled != 0));
    });
}

/// Checks whether ad blocking is enabled.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeIsAdBlockEnabled(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    let result = catch_unwind(|| {
        if with_engine(engine_ptr, NirvanaEngine::is_adblock_enabled).unwrap_or(false) {
            1
        } else {
            0
        }
    });
    result.unwrap_or(0)
}

/// Parses and registers a custom AdBlock Plus / uBlock filter rule string.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeAddAdBlockRule(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    rule: JString,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(rule_str) = env.get_string(&rule) else {
            return;
        };
        let rule_cow = rule_str.to_string_lossy();
        let _ = with_engine_mut(engine_ptr, |engine| engine.add_adblock_rule(&rule_cow));
    }));
}

/// Resets the blocked requests counter to zero.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeResetBlockedCount(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine(engine_ptr, NirvanaEngine::reset_blocked_count);
    });
}

/// Returns the active document `<title>` or null if unavailable.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetPageTitle(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine(engine_ptr, |engine| engine.page_title().map(str::to_string)).flatten() {
            Some(t) => env
                .new_string(t)
                .map(|s| s.into_raw())
                .unwrap_or(std::ptr::null_mut()),
            None => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Searches rendered document text for `query`, scrolls to `match_index`, and returns match count.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFindInPage(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    query: JString,
    match_index: jint,
) -> jint {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Ok(q_str) = env.get_string(&query) else {
            return 0;
        };
        let q: String = q_str.into();
        with_engine_mut(engine_ptr, |engine| {
            engine.find_in_page(&q, match_index.max(0) as usize) as jint
        })
        .unwrap_or(0)
    }))
    .unwrap_or(0)
}

/// Extracts Reader Mode HTML from the active DOM or returns null if empty.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeExtractReaderHtml(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        match with_engine(engine_ptr, NirvanaEngine::extract_reader_html).flatten() {
            Some(html) => env
                .new_string(html)
                .map(|s| s.into_raw())
                .unwrap_or(std::ptr::null_mut()),
            None => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Returns visible text snippet of the current document.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetPageTextSnippet(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    max_len: jint,
) -> jstring {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text = with_engine(engine_ptr, |engine| {
            engine.page_text_snippet(max_len.clamp(0, 65536) as usize)
        })
        .unwrap_or_default();
        env.new_string(text)
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Configures engine toggles: desktop_mode, https_only, js_enabled, force_dark, dnt.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeConfigure(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    desktop_mode: jboolean,
    https_only: jboolean,
    js_enabled: jboolean,
    force_dark: jboolean,
    do_not_track: jboolean,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, |engine| {
            engine.set_desktop_mode(desktop_mode != 0);
            engine.set_https_only(https_only != 0);
            engine.set_js_enabled(js_enabled != 0);
            engine.set_force_dark_mode(force_dark != 0);
            engine.set_do_not_track(do_not_track != 0);
        });
    });
}

/// Captures a lock-free `NavSnapshot` pointer so network downloading can execute without holding engine locks.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeBeginNavPrefetch(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    url: JString,
) -> jlong {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let url_str: String = match env.get_string(&url) {
            Ok(s) => s.into(),
            Err(_) => return 0,
        };
        with_engine(engine_ptr, |engine| {
            Box::into_raw(Box::new(engine.create_nav_snapshot(&url_str))) as jlong
        })
        .unwrap_or(0)
    }))
    .unwrap_or(0)
}

/// Executes HTTP download & concurrent CSS/image/script prefetch using `snapshot_ptr`, freeing `snapshot_ptr`
/// and returning a `Result<PreparedNavigation, String>` pointer (`0` only on panic/null).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeExecuteNavPrefetch(
    mut env: JNIEnv,
    _class: JClass,
    snapshot_ptr: jlong,
    url: JString,
) -> jlong {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        if snapshot_ptr == 0 {
            return 0;
        }
        let snap = unsafe { Box::from_raw(snapshot_ptr as *mut NavSnapshot) };
        let url_str: String = match env.get_string(&url) {
            Ok(s) => s.into(),
            Err(_) => return 0,
        };
        let res = Box::new(fetch_navigation_offline_safe(&url_str, &snap));
        Box::into_raw(res) as jlong
    }))
    .unwrap_or(0)
}

/// Commits (when `apply != 0`) or discards (`apply == 0`) a prefetched `Result<PreparedNavigation, String>` pointer.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCommitNavResult(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    result_ptr: jlong,
    apply: jboolean,
) -> jboolean {
    catch_unwind(|| {
        if result_ptr == 0 {
            return 0;
        }
        let boxed =
            unsafe { Box::from_raw(result_ptr as *mut Result<PreparedNavigation, String>) };
        if apply == 0 {
            return 0;
        }
        let lock_started = std::time::Instant::now();
        let mut guard = manager();
        let lock_ms = lock_started.elapsed().as_millis();
        let active = guard.active_id();
        let Some(tab) = guard.resolve_mut(engine_ptr as u64) else {
            return 0;
        };
        let Some(engine) = tab.engine.as_mut() else {
            return 0;
        };
let committed = match *boxed {
            // A file to download: the page and the history stay as they are.
            Ok(prepared) if prepared.download.is_some() => {
                engine.pending_download = prepared.download;
                0
            }
            Ok(prepared) => {
                // Paint now; the page's scripts run on the next timer tick, once this frame
                // is on screen and the tab lock has been let go.
                engine.apply_prepared_navigation_progressive(prepared);
                tab.commit_navigation();
                if active != Some(tab.id)
                    && let Some(engine) = tab.engine.as_mut()
                {
                    engine.release_framebuffer();
                }
                1
            }
            Err(e) => {
                engine.last_nav_error = Some(e);
                0
            }
        };
        if committed == 1 {
            let flush_started = std::time::Instant::now();
            let _ = guard.flush_profile();
            let flush_ms = flush_started.elapsed().as_millis();
            if let Some(engine) = guard.resolve_mut(engine_ptr as u64).and_then(|t| t.engine.as_mut()) {
                engine.note_load_step(&format!(" lock_wait={lock_ms}ms profile_save={flush_ms}ms"));
            }
        }
        committed
    })
    .unwrap_or(0)
}

// --- Browsing profile on disk (see `ProfileStore.kt`) ---

/// Points the session at the app's profile directory and loads the cookies and
/// `localStorage` saved there. Returns how many cookies and entries were loaded, or `-1`
/// when the directory cannot be used.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_ProfileStore_nativeSetProfileDir(
    mut env: JNIEnv,
    _class: JClass,
    path: JString,
) -> jint {
    let Ok(path) = env.get_string(&path).map(String::from) else {
        return -1;
    };
    catch_unwind(|| match manager().set_profile_dir(std::path::Path::new(&path)) {
        Ok(load) => (load.cookies + load.storage_entries).min(jint::MAX as usize) as jint,
        Err(e) => {
            log_android(&format!("profile dir unusable: {e}"));
            -1
        }
    })
    .unwrap_or(-1)
}

/// Writes changed cookies and `localStorage` to the profile directory. Returns true when
/// something was written.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_ProfileStore_nativeFlushProfile(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    catch_unwind(|| match manager().flush_profile() {
        Ok(wrote) => wrote as jboolean,
        Err(e) => {
            log_android(&format!("profile save failed: {e}"));
            0
        }
    })
    .unwrap_or(0)
}

// --- Site permissions and web notifications (see `SitePermissionsBridge.kt`) ---

/// Takes what a tab's page is waiting on the app for (permission prompts, notifications to
/// show, notifications it closed) as JSON, or null when nothing is waiting.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SitePermissionsBridge_nativeTakeSiteRequests(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let json = catch_unwind(|| with_engine_mut(engine_ptr, NirvanaEngine::take_site_requests_json).flatten())
        .ok()
        .flatten();
    match json {
        Some(json) => env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

/// Records the user's answer to a permission prompt: `1` allow, `0` block, anything else
/// dismissed. Saves the decision to the profile.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SitePermissionsBridge_nativeAnswerPermission(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    origin: JString,
    kind: JString,
    answer: jint,
) -> jboolean {
    let (Ok(origin), Ok(kind)) = (
        env.get_string(&origin).map(String::from),
        env.get_string(&kind).map(String::from),
    ) else {
        return 0;
    };
    let granted = match answer {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    };
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let told = with_engine_mut(engine_ptr, |engine| engine.answer_permission(&origin, &kind, granted))
            .unwrap_or(false);
        let _ = manager().flush_profile();
        told as jboolean
    }))
    .unwrap_or(0)
}

/// Reports a click (`"click"`) or dismissal (`"close"`) of a page's notification.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SitePermissionsBridge_nativeNotificationEvent(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    id: jlong,
    event: JString,
) -> jboolean {
    let Ok(event) = env.get_string(&event).map(String::from) else {
        return 0;
    };
    if id <= 0 {
        return 0;
    }
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| engine.notification_event(id as u64, &event)).unwrap_or(false)
            as jboolean
    }))
    .unwrap_or(0)
}

/// Lists saved site permissions as JSON `[{"origin","kind","allowed"}]` for settings.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SitePermissionsBridge_nativeListSitePermissions(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let json = catch_unwind(|| {
        let list = manager().shared_permissions().borrow().list();
        let items: Vec<String> = list
            .iter()
            .map(|(origin, kind, allowed)| {
                format!(
                    "{{\"origin\":\"{}\",\"kind\":\"{}\",\"allowed\":{}}}",
                    crate::sandbox::json_escape(origin),
                    crate::sandbox::json_escape(kind),
                    allowed
                )
            })
            .collect();
        format!("[{}]", items.join(","))
    })
    .unwrap_or_else(|_| "[]".to_string());
    env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Forgets a saved site permission so the site may ask again (`allowed`: -1), or sets it
/// (`1` allow, `0` block), from the settings screen.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SitePermissionsBridge_nativeSetSitePermission(
    mut env: JNIEnv,
    _class: JClass,
    origin: JString,
    kind: JString,
    allowed: jint,
) {
    let (Ok(origin), Ok(kind)) = (
        env.get_string(&origin).map(String::from),
        env.get_string(&kind).map(String::from),
    ) else {
        return;
    };
    let granted = match allowed {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    };
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut guard = manager();
        guard.shared_permissions().borrow_mut().set(&origin, &kind, granted);
        let _ = guard.flush_profile();
    }));
}

// --- Sandbox profile, crash surface, and read-only telemetry (see `SandboxBridge.kt`) ---

/// Sets the sandbox profile of a tab (`0` = standard, `1` = strict).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SandboxBridgeKt_nativeSetSandboxProfile(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    profile: jint,
) -> jboolean {
    catch_unwind(|| {
        let applied = with_engine_mut(engine_ptr, |engine| {
            engine.set_sandbox_profile(crate::sandbox::SandboxProfile::from_code(profile));
        });
        if applied.is_some() { 1 } else { 0 }
    })
    .unwrap_or(0)
}

/// Returns the sandbox profile of a tab (`0` = standard, `1` = strict).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SandboxBridgeKt_nativeGetSandboxProfile(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jint {
    catch_unwind(|| with_engine(engine_ptr, |engine| engine.sandbox_profile().code()).unwrap_or(0))
        .unwrap_or(0)
}

/// Returns the read-only sandbox telemetry JSON of a tab (`null` when the tab is gone).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SandboxBridgeKt_nativeGetSandboxTelemetry(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine(engine_ptr, |engine| engine.telemetry_json()) else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Returns the crash surface JSON of a tab: crashed flag, panic count, and reason.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SandboxBridgeKt_nativeGetCrashState(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine(engine_ptr, |engine| engine.crash_state_json()) else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Returns whether a tab is marked crashed by a panic or the render watchdog.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SandboxBridgeKt_nativeIsTabCrashed(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    catch_unwind(|| {
        if with_engine(engine_ptr, |engine| engine.is_crashed()).unwrap_or(false) {
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// Clears the crashed mark of a tab without touching its document.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SandboxBridgeKt_nativeClearCrash(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) {
    let _ = catch_unwind(|| {
        let _ = with_engine_mut(engine_ptr, NirvanaEngine::clear_crash);
    });
}

/// Returns the `budget_exhausted` reasons of the current document as a JSON array.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_SandboxBridgeKt_nativeGetBudgetReasons(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(json) = with_engine(engine_ptr, |engine| {
            format!(
                "[{}]",
                engine
                    .budget_reasons()
                    .iter()
                    .map(|r| format!("\"{}\"", escape_json(r)))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        }) else {
            return std::ptr::null_mut();
        };
        match env.new_string(json) {
            Ok(s) => s.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

// --- Multi-tab session exports (see `TabsBridge.kt`) ---

/// Creates a tab with its own engine and returns the new tab id (also an engine handle).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabCreate(
    _env: JNIEnv,
    _class: JClass,
    width: jint,
    height: jint,
    is_private: jboolean,
) -> jlong {
    catch_unwind(|| {
        manager().create_tab(is_private != 0, width.max(1) as u32, height.max(1) as u32) as jlong
    })
    .unwrap_or(0)
}

/// Closes a tab and returns the new active tab id (`0` when the session is empty).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabClose(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
) -> jlong {
    catch_unwind(|| manager().close_tab(tab_id as TabId).unwrap_or(0) as jlong).unwrap_or(0)
}

/// Closes every tab of the session.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabCloseAll(
    _env: JNIEnv,
    _class: JClass,
) {
    let _ = catch_unwind(|| manager().close_all());
}

/// Selects a tab, releases the framebuffers of the other tabs, and reports whether the
/// tab first has to be restored (rebuild + deferred re-navigation) by the caller.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabSelect(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
) -> jboolean {
    catch_unwind(|| {
        let selection = manager().select(tab_id as TabId);
        if selection.needs_restore { 1 } else { 0 }
    })
    .unwrap_or(0)
}

/// Rebuilds the engine of a frozen tab without blocking on the network.
/// Returns true when the caller must re-navigate to the tab's URL.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabRestore(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
) -> jboolean {
    catch_unwind(|| match manager().restore(tab_id as TabId) {
        Ok(Some(_)) => 1,
        _ => 0,
    })
    .unwrap_or(0)
}

/// Serializes the session to JSON for the Android tab switcher.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabList(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    catch_unwind(std::panic::AssertUnwindSafe(|| {
        let json = manager().list_json();
        match env.new_string(json) {
            Ok(js) => js.into_raw(),
            Err(_) => std::ptr::null_mut(),
        }
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Returns the active tab id (`0` when the session is empty).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabActive(
    _env: JNIEnv,
    _class: JClass,
) -> jlong {
    catch_unwind(|| manager().active_id().unwrap_or(0) as jlong).unwrap_or(0)
}

/// Returns the number of open tabs.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabCount(
    _env: JNIEnv,
    _class: JClass,
) -> jint {
    catch_unwind(|| manager().len() as jint).unwrap_or(0)
}

/// Marks a tab private or normal. Returns true when the caller must re-navigate it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabSetPrivate(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
    is_private: jboolean,
) -> jboolean {
    catch_unwind(|| {
        if manager().set_private(tab_id as TabId, is_private != 0) {
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// Clears cookies, Web Storage, and cached images of a tab.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_TabsBridgeKt_nativeTabClearData(
    _env: JNIEnv,
    _class: JClass,
    tab_id: jlong,
) {
    let _ = catch_unwind(|| {
        manager().clear_data(tab_id as TabId);
    });
}

fn escape_json(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Any other control character would make the JSON invalid.
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Whether the page holds an image animation with frames left to show: the event loop
/// keeps its fast tick while it does.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeHasActiveAnimations(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    with_engine(engine_ptr, |engine| engine.has_active_animations()).map_or(0, |v| if v { 1 } else { 0 })
}

/// Walks the page's image animations, swapping any due frame into the image map.
/// Returns true when at least one frame changed (the page needs a repaint).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeAdvanceAnimations(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jboolean {
    with_engine_mut(engine_ptr, |engine| engine.advance_animations()).map_or(0, |v| if v { 1 } else { 0 })
}

/// Returns the smooth-scroll scheduler's recommended loop sleep delay in milliseconds.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetRecommendedLoopDelayMs(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jlong {
    with_engine_mut(engine_ptr, |engine| engine.recommended_loop_delay_ms() as jlong)
        .unwrap_or(33)
}

/// Exports smooth-scroll & jank telemetry diagnostics as RFC-8259 JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetSmoothScrollTelemetryJson<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    engine_ptr: jlong,
) -> jstring {
    let json = catch_unwind(|| {
        with_engine(engine_ptr, NirvanaEngine::smooth_scroll_telemetry_json)
    })
    .ok()
    .flatten();
    match json {
        Some(json) => env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

/// Exports unified runtime health telemetry (search, viewport containment, scroll smoothness,
/// video streaming & image memory safety) as RFC-8259 JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetRuntimeHealthJson<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    engine_ptr: jlong,
) -> jstring {
    let json = catch_unwind(|| {
        with_engine(engine_ptr, NirvanaEngine::runtime_health_json)
    })
    .ok()
    .flatten();
    match json {
        Some(json) => env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

/// The page's on-screen `<video>` elements for inline playback; see
/// `NirvanaEngine::video_layers_json`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeVideoLayers(
    env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
) -> jstring {
    let json = catch_unwind(|| with_engine_mut(engine_ptr, NirvanaEngine::video_layers_json)).ok().flatten();
    match json {
        Some(json) => env.new_string(json).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

/// Where the last navigation's fetch time went (HTML, subresource wave, fonts).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeLastLoadBreakdown<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    engine_ptr: jlong,
) -> jni::sys::jstring {
    let text = catch_unwind(|| with_engine_mut(engine_ptr, |engine| engine.last_load_breakdown().to_string()).unwrap_or_default())
        .unwrap_or_default();
    env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Returns the current navigation progress in `[0.0, 1.0]` (`L-01`, `I-01`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetLoadProgress(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    engine_ptr: jlong,
) -> jni::sys::jfloat {
    catch_unwind(|| with_engine(engine_ptr, NirvanaEngine::load_progress).unwrap_or(0.0)).unwrap_or(0.0)
}

/// Returns a compact Core Web Vitals summary (`TTFB`/`FCP`/`LCP`/`CLS`, `L-25`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetWebVitalsSummary<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    engine_ptr: jlong,
) -> jni::sys::jstring {
    let text = catch_unwind(|| with_engine(engine_ptr, NirvanaEngine::web_vitals_summary).unwrap_or_default())
        .unwrap_or_default();
    env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Commits text from Android's `InputConnection.commitText` into the engine's IME controller (`F-20`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeImeCommitText(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    text: JString,
) -> jboolean {
    let ok = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text_str: String = match env.get_string(&text) {
            Ok(s) => s.into(),
            Err(_) => return false,
        };
        with_engine_mut(engine_ptr, |engine| engine.ime_commit_text(&text_str)).unwrap_or(false)
    }))
    .unwrap_or(false);
    if ok { 1 } else { 0 }
}

/// Updates the active composing span from Android's `InputConnection.setComposingText` (`F-20`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeImeSetComposingText(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    text: JString,
) -> jboolean {
    let ok = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let text_str: String = match env.get_string(&text) {
            Ok(s) => s.into(),
            Err(_) => return false,
        };
        with_engine_mut(engine_ptr, |engine| engine.ime_set_composing_text(&text_str))
            .unwrap_or(false)
    }))
    .unwrap_or(false);
    if ok { 1 } else { 0 }
}

/// Exports the Android TalkBack `AccessibilityNodeInfo` tree JSON (`I-10`, `K-02`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetTalkBackTreeJson<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    engine_ptr: jlong,
) -> jni::sys::jstring {
    let text = catch_unwind(|| {
        with_engine(engine_ptr, NirvanaEngine::export_talkback_tree_json).unwrap_or_default()
    })
    .unwrap_or_default();
    env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Dispatches a JSON-RPC 2.0 DevTools protocol request against the engine (`I-11`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeDispatchDevToolsRpc<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    engine_ptr: jlong,
    request_json: JString<'a>,
) -> jni::sys::jstring {
    let text = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let req: String = match env.get_string(&request_json) {
            Ok(s) => s.into(),
            Err(_) => return String::new(),
        };
        with_engine_mut(engine_ptr, |engine| engine.dispatch_devtools_rpc(&req))
            .unwrap_or_default()
    }))
    .unwrap_or_default();
    env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Returns a JSON summary of DevTools, Tab Isolation, Downloads, Reader & Find-in-Page (`I-11..I-13`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeGetBrowserUxStatusJson<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
    engine_ptr: jlong,
) -> jni::sys::jstring {
    let text = catch_unwind(|| {
        with_engine(engine_ptr, NirvanaEngine::browser_ux_status_json).unwrap_or_default()
    })
    .unwrap_or_default();
    env.new_string(text).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Evaluates Chrome-aligned autoplay policy for `origin` (`F-13`, `I-14..I-15`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeCheckAutoplayAllowed(
    mut env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    origin: JString,
    muted: jboolean,
    audio_only: jboolean,
    in_background: jboolean,
    now_ms: jlong,
) -> jboolean {
    let allowed = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let origin_str: String = match env.get_string(&origin) {
            Ok(s) => s.into(),
            Err(_) => return false,
        };
        with_engine_mut(engine_ptr, |engine| {
            engine.check_autoplay_allowed(
                &origin_str,
                muted != 0,
                audio_only != 0,
                in_background != 0,
                now_ms.max(0) as u64,
            )
        })
        .unwrap_or(false)
    }))
    .unwrap_or(false);
    if allowed { 1 } else { 0 }
}

/// Notifies the HTML User Activation state machine of a trusted user gesture (`I-16`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeNotifyUserActivation(
    _env: JNIEnv,
    _class: JClass,
    engine_ptr: jlong,
    now_ms: jlong,
) -> jboolean {
    let activated = catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_engine_mut(engine_ptr, |engine| {
            engine.notify_user_activation(now_ms.max(0) as u64)
        })
        .unwrap_or(false)
    }))
    .unwrap_or(false);
    if activated { 1 } else { 0 }
}

/// Compiles the page script environment for the calling thread, ahead of the first
/// navigation (see `NirvanaEngine::warm_up_script_environment`).
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeWarmUpScriptEnvironment(
    _env: JNIEnv,
    _class: JClass,
) {
    let _ = catch_unwind(NirvanaEngine::warm_up_script_environment);
}

/// The network's proxy, as Android reports it (`https.proxyHost` / `http.proxyHost`, the
/// port and `http.nonProxyHosts`): every engine connection tunnels through it. An empty
/// host means a direct connection.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeSetProxy(
    mut env: JNIEnv,
    _class: JClass,
    host: JString,
    port: jint,
    bypass: JString,
) {
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let host: String = env.get_string(&host).map(Into::into).unwrap_or_default();
        let bypass: String = env.get_string(&bypass).map(Into::into).unwrap_or_default();
        nirvana_net::proxy::set_proxy(crate::engine::android_proxy(&host, port, &bypass));
    }));
}

/// Fetches and renders a mobile-bounded SERP HTML page using the chosen search provider's
/// dedicated resolution chain without silent cross-engine DuckDuckGo hijacking.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFetchSearchSerpHtml<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    provider_name: JString<'a>,
    query: JString<'a>,
    dark_mode: jboolean,
) -> jni::sys::jstring {
    let html = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let provider_raw: String = match env.get_string(&provider_name) {
            Ok(s) => s.into(),
            Err(_) => return String::new(),
        };
        let query_str: String = match env.get_string(&query) {
            Ok(s) => s.into(),
            Err(_) => return String::new(),
        };
        if query_str.trim().is_empty() {
            return String::new();
        }
        let provider = match provider_raw.trim().to_ascii_uppercase().as_str() {
            "GOOGLE" => nirvana_net::search_engine::SearchProvider::Google,
            "BRAVE" => nirvana_net::search_engine::SearchProvider::Brave,
            "BING" => nirvana_net::search_engine::SearchProvider::Bing,
            "ECOSIA" => nirvana_net::search_engine::SearchProvider::Ecosia,
            "STARTPAGE" => nirvana_net::search_engine::SearchProvider::Startpage,
            _ => nirvana_net::search_engine::SearchProvider::DuckDuckGo,
        };
        let opts = nirvana_net::search_engine::SerpRenderOptions {
            theme: if dark_mode != 0 {
                nirvana_net::search_engine::SerpRenderTheme::Dark
            } else {
                nirvana_net::search_engine::SerpRenderTheme::Light
            },
            ..Default::default()
        };
        let dispatcher = nirvana_net::search_engine::SearchDispatcher::new(
            nirvana_net::search_engine::SearchRequestBuilder::default(),
            nirvana_net::search_engine::SerpHtmlRenderer::new(opts),
            std::time::Duration::from_secs(7),
        );
        let q = nirvana_net::search_engine::SearchQuery::new(provider, query_str);
        let outcome = dispatcher.execute_search(&q);
        outcome.html().to_string()
    }))
    .unwrap_or_default();
    if html.is_empty() {
        std::ptr::null_mut()
    } else {
        env.new_string(html).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
    }
}

/// Fetches search results via the official Google Programmable Search JSON API
/// (`customsearch/v1`) and renders a 100vw-bounded native SERP HTML document.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_NirvanaEngine_nativeFetchGoogleCustomSearchHtml<'a>(
    mut env: JNIEnv<'a>,
    _class: JClass<'a>,
    query: JString<'a>,
    api_key: JString<'a>,
    cx: JString<'a>,
    dark_mode: jboolean,
) -> jni::sys::jstring {
    let html = catch_unwind(std::panic::AssertUnwindSafe(|| {
        let query_str: String = match env.get_string(&query) {
            Ok(s) => s.into(),
            Err(_) => return String::new(),
        };
        let key_str: String = match env.get_string(&api_key) {
            Ok(s) => s.into(),
            Err(_) => return String::new(),
        };
        let cx_str: String = match env.get_string(&cx) {
            Ok(s) => s.into(),
            Err(_) => return String::new(),
        };
        if query_str.trim().is_empty() || key_str.trim().is_empty() || cx_str.trim().is_empty() {
            return String::new();
        }
        let opts = nirvana_net::search_engine::SerpRenderOptions {
            theme: if dark_mode != 0 {
                nirvana_net::search_engine::SerpRenderTheme::Dark
            } else {
                nirvana_net::search_engine::SerpRenderTheme::Light
            },
            ..Default::default()
        };
        let dispatcher = nirvana_net::search_engine::SearchDispatcher::new(
            nirvana_net::search_engine::SearchRequestBuilder::default(),
            nirvana_net::search_engine::SerpHtmlRenderer::new(opts),
            std::time::Duration::from_secs(7),
        );
        let q = nirvana_net::search_engine::SearchQuery::new(
            nirvana_net::search_engine::SearchProvider::Google,
            query_str,
        );
        let outcome = dispatcher.execute_google_custom_search(&q, &key_str, &cx_str);
        match outcome {
            nirvana_net::search_engine::SearchAttemptOutcome::Success { rendered_html, .. } => {
                rendered_html
            }
            _ => String::new(),
        }
    }))
    .unwrap_or_default();
    if html.is_empty() {
        std::ptr::null_mut()
    } else {
        env.new_string(html)
            .map(|s| s.into_raw())
            .unwrap_or(std::ptr::null_mut())
    }
}

/// The engine's build identity, `"<commit> · built <time>"`, baked in by `build.rs`.
///
/// The app shows it in Settings → About next to its own commit, so a stale
/// `libnirvana_engine.so` (older than the app around it) is visible at a glance.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_EngineInfoKt_nativeEngineBuildId(
    env: JNIEnv,
    _class: JClass,
) -> jstring {
    let id = concat!(env!("NIRVANA_ENGINE_GIT"), " · built ", env!("NIRVANA_ENGINE_BUILT"));
    match env.new_string(id) {
        Ok(js) => js.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}
