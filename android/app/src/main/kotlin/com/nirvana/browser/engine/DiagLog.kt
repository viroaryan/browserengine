package com.nirvana.browser.engine

import android.content.Context
import java.io.File
import java.util.concurrent.Executors

/**
 * Load-time and scroll-timing lines written to a small file on the phone.
 *
 * Some phones (vivo, for one) drop logcat output from release builds, so the numbers we
 * need to find slow pages never reach `adb logcat`. The same lines also go to this file
 * in the app's own external folder:
 *
 *     adb pull /sdcard/Android/data/com.nirvana.browser/files/diag/nirvana-diag.txt
 *
 * Only timings and the site's host name are written, never full URLs, page text or form
 * data. The file stays on the phone and is capped at about 512 KB (one older copy kept).
 */
object DiagLog {
    private const val MAX_BYTES = 512L * 1024
    private val writer = Executors.newSingleThreadExecutor { r -> Thread(r, "nirvana-diag").apply { isDaemon = true } }
    @Volatile private var file: File? = null

    fun init(context: Context) {
        val dir = context.getExternalFilesDir("diag") ?: File(context.filesDir, "diag")
        dir.mkdirs()
        file = File(dir, "nirvana-diag.txt")
    }

    /** Logs to logcat under [tag] and appends the same line to the diagnostics file. */
    fun i(tag: String, message: String) {
        android.util.Log.i(tag, message)
        val f = file ?: return
        val line = "${System.currentTimeMillis()} $tag $message\n"
        writer.execute {
            runCatching {
                if (f.length() > MAX_BYTES) {
                    val old = File(f.parentFile, "nirvana-diag.old.txt")
                    old.delete()
                    f.renameTo(old)
                }
                f.appendText(line)
            }
        }
    }

    /** The host of [url] only, so the log never holds paths, queries or tokens. */
    fun hostOf(url: String?): String =
        runCatching { java.net.URI(url ?: "").host }.getOrNull() ?: "-"
}
