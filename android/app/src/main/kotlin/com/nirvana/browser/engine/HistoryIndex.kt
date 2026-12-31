package com.nirvana.browser.engine

import org.json.JSONArray

/**
 * The engine's full-text history and bookmark index for the omnibox: BM25 text relevance
 * over titles and URLs, ranked together with frecency (how often and how lately a page was
 * visited, typed addresses weighted higher). The app's own store stays the source of truth;
 * this index is rebuilt from it at start-up and kept current as the user browses.
 *
 * Every call is a no-op (and [query] returns null) when the native library is missing, so
 * callers keep their own simple search as the fallback.
 */
object HistoryIndex {
    data class Suggestion(val url: String, val title: String, val bookmark: Boolean)

    private val ready: Boolean by lazy {
        try {
            NativeLibrary.ensure()
            NativeLibrary.isLoaded
        } catch (_: Throwable) {
            false
        }
    }

    @Volatile
    private var seeded = false

    val isSeeded: Boolean
        get() = seeded

    @JvmStatic private external fun nativeRebuild(history: String, bookmarks: String)
    @JvmStatic private external fun nativeRecordVisit(url: String, title: String, typed: Boolean, nowMs: Long)
    @JvmStatic private external fun nativeSetBookmark(url: String, title: String, on: Boolean, nowMs: Long)
    @JvmStatic private external fun nativeClearHistory()
    @JvmStatic private external fun nativeQuery(input: String, limit: Int, nowMs: Long): String?

    private inline fun guarded(block: () -> Unit) {
        if (!ready) return
        try {
            block()
        } catch (_: Throwable) {
            // An older library without these symbols: stay on the fallback search.
        }
    }

    /** One stored row as the rebuild payload line `url \t title \t timeMs`. */
    private fun line(url: String, title: String, atMs: Long): String =
        url.replace('\t', ' ').replace('\n', ' ') + "\t" +
            title.replace('\t', ' ').replace('\n', ' ').replace('\r', ' ') + "\t" + atMs

    /** Replaces the index with these stored rows: (url, title, time in ms). */
    fun rebuild(history: List<Triple<String, String, Long>>, bookmarks: List<Triple<String, String, Long>>) {
        guarded {
            nativeRebuild(
                history.joinToString("\n") { line(it.first, it.second, it.third) },
                bookmarks.joinToString("\n") { line(it.first, it.second, it.third) }
            )
            seeded = true
        }
    }

    fun recordVisit(url: String, title: String, typed: Boolean = false) =
        guarded { nativeRecordVisit(url, title, typed, System.currentTimeMillis()) }

    fun setBookmark(url: String, title: String, on: Boolean) =
        guarded { nativeSetBookmark(url, title, on, System.currentTimeMillis()) }

    fun clearHistory() = guarded { nativeClearHistory() }

    /** The best [limit] matches, or null when the index can't answer (use the fallback). */
    fun query(input: String, limit: Int): List<Suggestion>? {
        if (!ready || !seeded) return null
        val raw = try {
            nativeQuery(input, limit, System.currentTimeMillis())
        } catch (_: Throwable) {
            null
        } ?: return null
        return try {
            val arr = JSONArray(raw)
            List(arr.length()) { i ->
                val o = arr.getJSONObject(i)
                Suggestion(o.optString("url"), o.optString("title"), o.optBoolean("bookmark"))
            }
        } catch (_: Exception) {
            null
        }
    }
}
