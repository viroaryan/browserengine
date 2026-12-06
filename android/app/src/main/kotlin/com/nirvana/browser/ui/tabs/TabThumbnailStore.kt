package com.nirvana.browser.ui.tabs

import android.graphics.Bitmap
import android.util.LruCache

/**
 * Bounded in-memory thumbnail store keyed by [com.nirvana.browser.data.BrowserTab.id]
 * so the 2-column visual tab switcher can render live page screenshots without coupling
 * `BrowserTab` directly to Android `Bitmap` lifecycles during unit tests.
 */
object TabThumbnailStore {

    private const val MAX_ENTRIES = 24

    private val cache = object : LruCache<Long, Bitmap>(MAX_ENTRIES) {
        override fun entryRemoved(
            evicted: Boolean,
            key: Long,
            oldValue: Bitmap?,
            newValue: Bitmap?
        ) {
            if (oldValue != null && oldValue != newValue && !oldValue.isRecycled) {
                oldValue.recycle()
            }
        }
    }

    fun put(tabId: Long, bitmap: Bitmap?) {
        if (bitmap == null || bitmap.isRecycled) return
        cache.put(tabId, bitmap)
    }

    fun get(tabId: Long): Bitmap? {
        val bmp = cache.get(tabId)
        return if (bmp != null && !bmp.isRecycled) bmp else null
    }

    fun remove(tabId: Long) {
        cache.remove(tabId)
    }

    fun clear() {
        cache.evictAll()
    }
}
