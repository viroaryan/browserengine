package com.nirvana.browser.engine

/**
 * Loads `libnirvana_engine.so` exactly once, before any JNI call.
 *
 * Every JNI bridge file references [ensure] from a top-level property so the library is
 * loaded by the file's class initializer, even when the first native call comes from a
 * bridge other than [NirvanaEngine].
 */
internal object NativeLibrary {
    @Volatile
    private var loaded = false
    private var failure: UnsatisfiedLinkError? = null

    @JvmStatic
    @Synchronized
    fun ensure() {
        if (loaded) {
            return
        }
        failure?.let { throw it }
        try {
            System.loadLibrary("nirvana_engine")
            loaded = true
        } catch (e: UnsatisfiedLinkError) {
            failure = e
            System.err.println("Warning: libnirvana_engine.so not loaded: ${e.message}")
        }
    }

    val isLoaded: Boolean
        get() = loaded
}
