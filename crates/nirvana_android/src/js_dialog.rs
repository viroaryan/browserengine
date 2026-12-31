//! Page dialogs (`alert`, `confirm`, `prompt`) shown by the app.
//!
//! `JsDialogs.install()` (Kotlin) calls [`Java_com_nirvana_browser_engine_JsDialogs_nativeInstall`]
//! once, which keeps the JavaVM and the `JsDialogs` class. A script's dialog then calls
//! `JsDialogs.show(kind, origin, message, default, offerBlock)` from the engine's thread;
//! Kotlin shows the dialog on the UI thread and that call returns once the user answers,
//! so the script waits, as in every browser. The answer is `"<ok 0|1><block 0|1><text>"`,
//! or null when no dialog could be shown.
#![allow(unsafe_code)]

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use std::sync::OnceLock;

struct Bridge {
    vm: JavaVM,
    class: GlobalRef,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

/// Longest message or default text handed to the dialog.
const MAX_TEXT: usize = 10_000;

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_nirvana_browser_engine_JsDialogs_nativeInstall(env: JNIEnv, class: JClass) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (Ok(vm), Ok(class)) = (env.get_java_vm(), env.new_global_ref(class)) else { return };
        let _ = BRIDGE.set(Bridge { vm, class });
    }));
}

/// The user's answer to one dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub ok: bool,
    /// The user asked to stop this page's dialogs.
    pub block_more: bool,
    pub text: String,
}

/// Parses Kotlin's answer string.
pub fn parse_answer(raw: &str) -> Option<Answer> {
    let mut chars = raw.chars();
    let ok = chars.next()? == '1';
    let block_more = chars.next()? == '1';
    Some(Answer { ok, block_more, text: chars.as_str().to_string() })
}

fn clip(s: &str) -> &str {
    match s.char_indices().nth(MAX_TEXT) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Shows a dialog and waits for the user. None off Android, before install, or when
/// the app could not show it.
pub fn show(kind: i32, origin: &str, message: &str, default: &str, offer_block: bool) -> Option<Answer> {
    let bridge = BRIDGE.get()?;
    let mut env = bridge.vm.attach_current_thread_as_daemon().ok()?;
    let raw = env
        .with_local_frame(8, |env| -> jni::errors::Result<Option<String>> {
            let class: &JClass = bridge.class.as_obj().into();
            let o = env.new_string(clip(origin))?;
            let m = env.new_string(clip(message))?;
            let d = env.new_string(clip(default))?;
            let out = env.call_static_method(
                class,
                "show",
                "(ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;Z)Ljava/lang/String;",
                &[
                    JValue::Int(kind),
                    JValue::Object(&JObject::from(o)),
                    JValue::Object(&JObject::from(m)),
                    JValue::Object(&JObject::from(d)),
                    JValue::Bool(u8::from(offer_block)),
                ],
            );
            if env.exception_check()? {
                env.exception_clear()?;
                return Ok(None);
            }
            let out = out?.l()?;
            if out.is_null() {
                return Ok(None);
            }
            let s: String = env.get_string(&JString::from(out))?.into();
            Ok(Some(s))
        })
        .ok()??;
    parse_answer(&raw)
}

#[cfg(test)]
mod tests {
    use super::{parse_answer, Answer};

    #[test]
    fn answers_parse() {
        assert_eq!(parse_answer("10"), Some(Answer { ok: true, block_more: false, text: String::new() }));
        assert_eq!(parse_answer("01"), Some(Answer { ok: false, block_more: true, text: String::new() }));
        assert_eq!(parse_answer("10नमस्ते"), Some(Answer { ok: true, block_more: false, text: "नमस्ते".into() }));
        assert_eq!(parse_answer("1"), None);
        assert_eq!(parse_answer(""), None);
    }
}
