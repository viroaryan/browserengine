package com.nirvana.browser.engine

import android.util.Log
import java.io.File
import java.util.concurrent.Executors

/**
 * Keeps cookies and localStorage of normal tabs on disk, so sign-ins and site settings
 * survive closing the app. Private tabs never touch the profile.
 */
object ProfileStore {
    private const val TAG = "ProfileStore"
    private val writer = Executors.newSingleThreadExecutor { r ->
        Thread(r, "nirvana-profile").apply { isDaemon = true }
    }

    init {
        runCatching { NativeLibrary.ensure() }
    }

    /** Loads the saved profile from [dir]. Call once, before the first tab opens. */
    fun open(dir: File) {
        if (!NativeLibrary.isLoaded) return
        val loaded = nativeSetProfileDir(dir.absolutePath)
        if (loaded < 0) Log.w(TAG, "profile directory unusable: ${dir.absolutePath}")
    }

    /** Saves changed cookies and storage off the UI thread. */
    fun flushAsync() {
        if (!NativeLibrary.isLoaded) return
        writer.execute {
            try {
                nativeFlushProfile()
            } catch (t: Throwable) {
                Log.w(TAG, "profile save failed", t)
            }
        }
    }

    @JvmStatic private external fun nativeSetProfileDir(path: String): Int
    @JvmStatic private external fun nativeFlushProfile(): Boolean
}
