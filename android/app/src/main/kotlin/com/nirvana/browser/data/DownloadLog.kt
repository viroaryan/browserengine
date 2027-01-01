package com.nirvana.browser.data

import android.content.Context

/**
 * The files this app downloaded, newest first, for the Downloads sheet. A link download
 * has the system download manager's [Entry.managerId]; a file a page made itself (a web
 * app's Export) has the [Entry.contentUri] it was written to. Only the list lives here:
 * removing an entry leaves the file in Downloads.
 */
class DownloadLog(context: Context) {

    class Entry(
        val name: String,
        val sourceUrl: String,
        val mime: String,
        val time: Long,
        val managerId: Long = -1L,
        val contentUri: String = "",
        val size: Long = -1L
    )

    private val prefs = context.getSharedPreferences("nirvana_downloads", Context.MODE_PRIVATE)

    fun entries(): List<Entry> = decode(prefs.getString(KEY, "").orEmpty())

    fun add(entry: Entry) {
        val list = listOf(entry) + entries()
        prefs.edit().putString(KEY, encode(list.take(MAX))).apply()
    }

    fun remove(entry: Entry) {
        val list = entries().filterNot { same(it, entry) }
        prefs.edit().putString(KEY, encode(list)).apply()
    }

    fun clear() {
        prefs.edit().remove(KEY).apply()
    }

    companion object {
        private const val KEY = "entries"
        const val MAX = 100
        private const val FIELD = '\u001F'
        private const val LINE = '\n'

        fun same(a: Entry, b: Entry): Boolean =
            a.time == b.time && a.name == b.name && a.managerId == b.managerId

        private fun clean(s: String) = s.replace(FIELD, ' ').replace(LINE, ' ')

        /** One line per entry, fields split by the unit separator (never in a file name). */
        fun encode(list: List<Entry>): String = list.joinToString(LINE.toString()) { e ->
            listOf(clean(e.name), clean(e.sourceUrl), clean(e.mime), e.time.toString(),
                e.managerId.toString(), clean(e.contentUri), e.size.toString()).joinToString(FIELD.toString())
        }

        fun decode(text: String): List<Entry> = text.split(LINE).mapNotNull { line ->
            val f = line.split(FIELD)
            if (f.size < 7 || f[0].isEmpty()) return@mapNotNull null
            Entry(
                name = f[0], sourceUrl = f[1], mime = f[2],
                time = f[3].toLongOrNull() ?: return@mapNotNull null,
                managerId = f[4].toLongOrNull() ?: -1L,
                contentUri = f[5], size = f[6].toLongOrNull() ?: -1L
            )
        }

        /** What kind of file it is, for its icon and colour. */
        fun kindOf(name: String, mime: String): Kind {
            val ext = name.substringAfterLast('.', "").lowercase()
            return when {
                mime.startsWith("image/") || ext in setOf("png", "jpg", "jpeg", "gif", "webp", "svg", "heic", "avif", "bmp") -> Kind.IMAGE
                mime.startsWith("video/") || ext in setOf("mp4", "webm", "mkv", "mov", "avi", "3gp") -> Kind.VIDEO
                mime.startsWith("audio/") || ext in setOf("mp3", "m4a", "aac", "ogg", "opus", "wav", "flac") -> Kind.AUDIO
                mime == "application/pdf" || ext == "pdf" -> Kind.PDF
                mime == "application/vnd.android.package-archive" || ext in setOf("apk", "apks", "xapk") -> Kind.APP
                ext in setOf("zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz") || mime.contains("zip") -> Kind.ARCHIVE
                mime.startsWith("text/") || ext in setOf("txt", "csv", "json", "md", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "rtf", "html", "htm") -> Kind.DOCUMENT
                else -> Kind.OTHER
            }
        }

        /** 1536 → "1.5 KB", using the 1024 steps the system's file apps show. */
        fun sizeLabel(bytes: Long): String {
            if (bytes < 0) return ""
            if (bytes < 1024) return "$bytes B"
            val units = listOf("KB", "MB", "GB", "TB")
            var v = bytes / 1024.0
            var i = 0
            while (v >= 1024 && i < units.lastIndex) {
                v /= 1024
                i += 1
            }
            val shown = if (v >= 100 || v == Math.floor(v)) v.toLong().toString() else String.format(java.util.Locale.US, "%.1f", v)
            return "$shown ${units[i]}"
        }
    }

    enum class Kind { IMAGE, VIDEO, AUDIO, PDF, APP, ARCHIVE, DOCUMENT, OTHER }
}
