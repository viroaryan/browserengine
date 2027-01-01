package com.nirvana.browser.engine

import android.app.DownloadManager
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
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
    fun start(context: Context, offerJson: String, cookie: String?): String? {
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
        offer.optString("mime").takeIf { it.isNotEmpty() }?.let { request.setMimeType(it) }
        if (!cookie.isNullOrEmpty()) request.addRequestHeader("Cookie", cookie)
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                request.setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, name)
            } else {
                request.setDestinationInExternalFilesDir(context, Environment.DIRECTORY_DOWNLOADS, name)
            }
            val manager = context.getSystemService(DownloadManager::class.java) ?: return null
            manager.enqueue(request)
            name
        } catch (_: IllegalArgumentException) {
            null
        } catch (_: IllegalStateException) {
            null
        } catch (_: SecurityException) {
            null
        }
    }
}
