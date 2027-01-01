package com.nirvana.browser.engine

import android.app.DownloadManager
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import java.io.File
import java.io.IOException
import org.json.JSONException
import org.json.JSONObject

/**
 * Saves a file a page links to (an attachment, an archive, an app, a document) with the
 * system's download manager, which shows its progress and lets the user open it when it
 * is done. It goes to Downloads (the app's own Downloads folder before Android 10, where
 * the shared one needs a storage permission), fetched with the page's cookies so a
 * signed-in download works.
 */
object Downloads {
    /** The file name the download was started under, or null when it could not start. */
    fun start(context: Context, offerJson: String, cookie: String?, onStarted: ((id: Long) -> Unit)? = null): String? {
        val offer = try {
            JSONObject(offerJson)
        } catch (_: JSONException) {
            return null
        }
        val url = offer.optString("url")
        val name = offer.optString("filename").ifEmpty { "download" }
        val scheme = AppLinks.schemeOf(url)
        if (scheme != "http" && scheme != "https") return null
        val request = DownloadManager.Request(Uri.parse(url))
            .setTitle(name)
            .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
        // Without a known type the server's type is used.
        offer.optString("mime").takeIf { it.isNotEmpty() && it != "application/octet-stream" }?.let { request.setMimeType(it) }
        if (!cookie.isNullOrEmpty()) request.addRequestHeader("Cookie", cookie)
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                request.setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, name)
            } else {
                request.setDestinationInExternalFilesDir(context, Environment.DIRECTORY_DOWNLOADS, name)
            }
            val manager = context.getSystemService(DownloadManager::class.java) ?: return null
            val id = manager.enqueue(request)
            onStarted?.invoke(id)
            name
        } catch (_: IllegalArgumentException) {
            null
        } catch (_: IllegalStateException) {
            null
        } catch (_: SecurityException) {
            null
        }
    }

    /**
     * Writes a file the page made itself (a web app's Export button, a `blob:` or `data:`
     * link) to Downloads, under the name the page gave. Returns the name it was saved
     * under, or null. Runs on a background thread: the file can be large.
     */
    fun save(context: Context, offerJson: String, bytes: ByteArray, onSaved: ((uri: Uri?) -> Unit)? = null): String? {
        val offer = try {
            JSONObject(offerJson)
        } catch (_: JSONException) {
            return null
        }
        val name = offer.optString("filename").ifEmpty { "download" }
        val mime = offer.optString("mime").ifEmpty { "application/octet-stream" }
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                val resolver = context.contentResolver
                val values = ContentValues().apply {
                    put(MediaStore.MediaColumns.DISPLAY_NAME, name)
                    put(MediaStore.MediaColumns.MIME_TYPE, mime)
                    put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }
                val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return null
                val written = resolver.openOutputStream(uri)?.use { it.write(bytes); true } ?: false
                if (!written) {
                    resolver.delete(uri, null, null)
                    return null
                }
                values.clear()
                values.put(MediaStore.MediaColumns.IS_PENDING, 0)
                resolver.update(uri, values, null, null)
                onSaved?.invoke(uri)
                name
            } else {
                // Before Android 10 the shared folder needs a storage permission.
                val dir = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: return null
                dir.mkdirs()
                var n = 0
                var file = File(dir, name)
                while (file.exists() && n < 1000) {
                    n += 1
                    file = File(dir, numberedName(name, n))
                }
                file.writeBytes(bytes)
                onSaved?.invoke(null)
                file.name
            }
        } catch (_: IOException) {
            null
        } catch (_: SecurityException) {
            null
        } catch (_: IllegalArgumentException) {
            null
        } catch (_: IllegalStateException) {
            null
        }
    }

    /** `report.csv` → `report (2).csv`: the name of the [n]th file saved under one name. */
    fun numberedName(name: String, n: Int): String {
        val dot = name.lastIndexOf('.')
        return if (dot > 0) "${name.substring(0, dot)} ($n)${name.substring(dot)}" else "$name ($n)"
    }
}
