package com.nirvana.browser.engine

// Trigger the shared native load in this file's class initializer.
@Suppress("unused")
private val nativeLibraryLoaded = NativeLibrary.ensure()

/**
 * JNI bridge for the native sandbox: resource profile, crash surface, and read-only
 * enforcement telemetry used by the settings / diagnostics screen.
 *
 * Engine handles are tab ids (see `TabsBridge.kt`). `0` addresses the active tab.
 */

/** Sandbox profile: balanced defaults. */
const val SANDBOX_PROFILE_STANDARD: Int = 0

/** Sandbox profile: tight caps for hostile or low-memory tabs. */
const val SANDBOX_PROFILE_STRICT: Int = 1

/**
 * Sets the sandbox profile of a tab.
 * Returns true when the handle resolved to a live tab.
 */
internal external fun nativeSetSandboxProfile(handle: Long, profile: Int): Boolean

/** Returns the sandbox profile of a tab. */
internal external fun nativeGetSandboxProfile(handle: Long): Int

/**
 * Returns read-only telemetry JSON of a tab: counters for blocked scripts, quota
 * rejections, CSP/mixed-content refusals, truncated budgets, watchdog trips, panics,
 * and retained storage bytes. `null` when the tab is gone.
 */
internal external fun nativeGetSandboxTelemetry(handle: Long): String?

/** Returns the crash surface JSON of a tab: crashed flag, panic count, and reason. */
internal external fun nativeGetCrashState(handle: Long): String?

/** Returns whether a tab is marked crashed by a panic or the render watchdog. */
internal external fun nativeIsTabCrashed(handle: Long): Boolean

/** Clears the crashed mark of a tab without touching its document. */
internal external fun nativeClearCrash(handle: Long)

/** Returns the `budget_exhausted` reasons of the current document as a JSON array. */
internal external fun nativeGetBudgetReasons(handle: Long): String?
