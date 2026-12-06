package com.nirvana.browser.engine

// Trigger the shared native load in this file's class initializer.
@Suppress("unused")
private val nativeLibraryLoaded = NativeLibrary.ensure()

/**
 * JNI bridge for the native multi-tab session.
 *
 * Engine handles are tab ids: the per-engine `NirvanaEngine` exports accept a tab id
 * and use it to reach that tab's isolated native engine. Tab ids are stable for the
 * lifetime of a tab and only become invalid once [nativeTabClose] or
 * [nativeTabCloseAll] released it.
 */

/** Creates a tab with its own engine and returns the new tab id. */
internal external fun nativeTabCreate(width: Int, height: Int, isPrivate: Boolean): Long

/** Closes a tab and returns the new active tab id (`0` when the session is empty). */
internal external fun nativeTabClose(tabId: Long): Long

/** Closes every tab of the session. */
internal external fun nativeTabCloseAll()

/**
 * Selects a tab and releases the framebuffers of every other tab.
 * Returns true when the tab first has to be rebuilt by [nativeTabRestore].
 */
internal external fun nativeTabSelect(tabId: Long): Boolean

/**
 * Rebuilds the engine of an evicted tab without blocking on the network.
 * Returns true when the caller still has to re-navigate to the tab's URL.
 */
internal external fun nativeTabRestore(tabId: Long): Boolean

/** Serializes the session to JSON: `{"active":id,"maxLive":3,"tabs":[...]}`. */
internal external fun nativeTabList(): String?

/** Active tab id, or `0` when the session is empty. */
internal external fun nativeTabActive(): Long

/** Number of open tabs. */
internal external fun nativeTabCount(): Int

/** Marks a tab private or normal. Returns true when the tab must be re-navigated. */
internal external fun nativeTabSetPrivate(tabId: Long, isPrivate: Boolean): Boolean

/** Clears cookies, Web Storage, and cached images of a tab. */
internal external fun nativeTabClearData(tabId: Long)
