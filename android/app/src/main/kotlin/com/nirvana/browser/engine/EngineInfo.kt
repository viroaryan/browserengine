package com.nirvana.browser.engine

/** `"<commit> · built <time>"` of the loaded engine library. */
private external fun nativeEngineBuildId(): String?

/**
 * Which engine library the app is running, so a stale `libnirvana_engine.so` (left in
 * `src/main/jniLibs` from an older build) can't go unnoticed.
 */
object EngineInfo {

    private val HASH = Regex("[0-9a-f]{7,40}")

    sealed class State {
        /** The engine reports its commit; [commit] has no `-dirty` suffix. */
        data class Built(val id: String, val commit: String) : State()

        /** The library loaded but predates build ids: an engine from before 1 January 2027. */
        object Old : State()

        /** No engine library in the APK (or it failed to load). */
        object Missing : State()
    }

    fun state(): State = try {
        NativeLibrary.ensure()
        if (!NativeLibrary.isLoaded) {
            State.Missing
        } else {
            val id = nativeEngineBuildId()
            if (id.isNullOrBlank()) State.Old else State.Built(id, commitOf(id))
        }
    } catch (_: UnsatisfiedLinkError) {
        if (NativeLibrary.isLoaded) State.Old else State.Missing
    }

    /** The bare commit hash at the start of a build id: `"a1b2c3d-dirty · built …"` → `"a1b2c3d"`. */
    fun commitOf(id: String): String = id.substringBefore(' ').removeSuffix("-dirty")

    /** Whether two short hashes name the same commit (git may print them at different lengths). */
    fun sameCommit(a: String, b: String): Boolean {
        val x = a.removeSuffix("-dirty").lowercase()
        val y = b.removeSuffix("-dirty").lowercase()
        if (!HASH.matches(x) || !HASH.matches(y)) return false
        return x.startsWith(y) || y.startsWith(x)
    }
}
