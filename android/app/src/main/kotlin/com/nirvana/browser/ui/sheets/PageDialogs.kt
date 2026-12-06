package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.net.Uri
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.engine.FrameMetrics
import com.nirvana.browser.ui.chrome.DrawableFactory

/**
 * Clean AlertDialog builders for Site Security inspection, Tracker Shield controls,
 * Pin-to-Home Shortcut creation, and Browsing Data cleanup.
 */
object PageDialogs {

    fun showSiteSecurity(
        activity: Activity,
        tab: BrowserTab,
        jsEnabled: Boolean,
        metrics: FrameMetrics? = null,
        onOpenShield: () -> Unit = {}
    ) {
        val host = if (tab.isOnHome) "nirvana://home" else (Uri.parse(tab.url).host ?: tab.url)
        val isHttps = tab.url.startsWith("https://")
        val title = if (tab.isOnHome) "Nirvana Start Page" else tab.title.ifBlank { host }
        val msg = StringBuilder().apply {
            when {
                tab.isOnHome -> append("Built-in private start screen powered by Nirvana's native pure-Rust engine.\n")
                isHttps -> append("Connection: Encrypted (HTTPS / TLS)\n")
                else -> append("Connection: Unencrypted (HTTP)\n")
            }
            append("Host: $host\n")
            append("Viewport: ${if (tab.desktopMode) "Desktop" else "Mobile"} | JS: ${if (jsEnabled) "ON" else "OFF"}")
            if (!tab.isOnHome && metrics != null) {
                append("\n\nEngine Frame Telemetry:\n")
                append("Parse: ${"%.1f".format(metrics.parseMs)} ms | Style: ${"%.1f".format(metrics.styleMs)} ms\n")
                append("Layout: ${"%.1f".format(metrics.layoutMs)} ms | Raster: ${"%.1f".format(metrics.rasterMs)} ms")
            }
        }
        val builder = AlertDialog.Builder(activity)
            .setTitle(title)
            .setMessage(msg.toString())
            .setNeutralButton("Protection") { _, _ -> onOpenShield() }
            .setNegativeButton("Close", null)
        if (!tab.isOnHome && tab.url.isNotEmpty()) {
            builder.setPositiveButton("Copy URL") { _, _ ->
                val cm = activity.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("URL", tab.url))
                Toast.makeText(activity, "URL copied", Toast.LENGTH_SHORT).show()
            }
        } else {
            builder.setPositiveButton("OK", null)
        }
        builder.show()
    }

    fun showShieldStatus(
        activity: Activity,
        adBlockEnabled: Boolean,
        blockedCount: Long,
        onToggleAdBlock: (Boolean) -> Unit,
        onResetCount: () -> Unit = {}
    ) {
        val statusText = if (adBlockEnabled) "Active (Network + Cosmetic Blocker)" else "Paused"
        AlertDialog.Builder(activity)
            .setTitle(activity.getString(R.string.shield_title))
            .setMessage(
                "Trackers & Ads Blocked: $blockedCount\n" +
                    "Status: $statusText\n\n" +
                    "Nirvana intercepts ad networks, analytics beacons, and cosmetic banners directly inside the pure-Rust HTTP stack."
            )
            .setPositiveButton(if (adBlockEnabled) "Pause Shield" else "Enable Shield") { _, _ ->
                onToggleAdBlock(!adBlockEnabled)
            }
            .setNeutralButton("Reset Counter") { _, _ ->
                onResetCount()
            }
            .setNegativeButton("Close", null)
            .show()
    }

    fun showAddShortcut(
        activity: Activity,
        prefillTitle: String = "",
        prefillUrl: String = "",
        onAdd: (title: String, normalizedUrl: String) -> Unit
    ) {
        val padH = DrawableFactory.dp(activity, 20)
        val padV = DrawableFactory.dp(activity, 12)
        val layout = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(padH, padV, padH, padV)
        }
        val etTitle = EditText(activity).apply {
            hint = "Site Name (e.g. GitHub)"
            setText(prefillTitle)
        }
        val etUrl = EditText(activity).apply {
            hint = "https://example.com"
            setText(prefillUrl)
        }
        layout.addView(etTitle)
        layout.addView(etUrl)

        AlertDialog.Builder(activity)
            .setTitle("Pin Shortcut to Home")
            .setView(layout)
            .setPositiveButton("Add") { _, _ ->
                val rawUrl = etUrl.text.toString().trim()
                if (rawUrl.isEmpty()) {
                    Toast.makeText(activity, "Please enter a valid URL", Toast.LENGTH_SHORT).show()
                    return@setPositiveButton
                }
                val finalUrl = if (rawUrl.contains("://")) rawUrl else "https://$rawUrl"
                val finalTitle = etTitle.text.toString().trim().ifEmpty { finalUrl }
                onAdd(finalTitle, finalUrl)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    fun showClearDataConfirm(activity: Activity, onConfirm: () -> Unit) {
        AlertDialog.Builder(activity)
            .setTitle("Clear Browsing Data")
            .setMessage("Clear browsing history, session cookies, site storage, and cached web resources?")
            .setPositiveButton("Clear All") { _, _ -> onConfirm() }
            .setNegativeButton("Cancel", null)
            .show()
    }
}
