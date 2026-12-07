package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.text.InputType
import android.view.Gravity
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.engine.FrameMetrics
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole
import com.nirvana.browser.ui.theme.Type

/** Site information and tracker blocking sheets, plus the small add-shortcut and clear-data dialogs. */
object PageDialogs {

    fun showSiteSecurity(
        activity: Activity,
        tab: BrowserTab,
        jsEnabled: Boolean,
        palette: BrowserPalette,
        metrics: FrameMetrics? = null,
        onOpenShield: () -> Unit = {}
    ) {
        val p = palette
        val host = SiteIcons.hostOf(tab.url) ?: tab.url
        val isHttps = tab.url.startsWith("https://")
        val f = BrowserListsSheet.frame(activity, p, host)

        val head = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(Ui.dp(activity, 20), 0, Ui.dp(activity, 20), Ui.dp(activity, 8))
        }
        val logo = ImageView(activity).apply {
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 20), Ui.dp(activity, 20)).apply {
                marginEnd = Ui.dp(activity, 10)
            }
        }
        SiteIcons.bind(logo, tab.url, null, tab.title, p, fetch = false)
        head.addView(logo)
        head.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, tab.title.ifBlank { host }, 1))
        f.body.addView(head)

        f.body.addView(Ui.row(
            activity, p,
            if (isHttps) R.drawable.ic_lock else R.drawable.ic_lock_open,
            if (isHttps) "Connection is secure" else "Connection is not secure",
            if (isHttps) "Information you send to this site is encrypted in transit."
            else "Don't enter passwords or payment details on this site.",
            iconTint = if (isHttps) p.primaryText else p.dangerColor,
            titleColor = if (isHttps) p.primaryText else p.dangerColor
        ))
        f.body.addView(Ui.row(
            activity, p, R.drawable.ic_code,
            if (jsEnabled) "JavaScript is on" else "JavaScript is off",
            "Change this in Settings, under Sites."
        ))
        f.body.addView(Ui.row(
            activity, p, R.drawable.ic_desktop,
            if (tab.desktopMode) "Showing the desktop site" else "Showing the mobile site"
        ))
        if (metrics != null) {
            f.body.addView(Ui.row(
                activity, p, R.drawable.ic_info,
                "How Nirvana drew this page",
                "Parse %.0f ms · Style %.0f ms · Layout %.0f ms · Paint %.0f ms".format(
                    metrics.parseMs, metrics.styleMs, metrics.layoutMs, metrics.rasterMs
                )
            ))
        }
        f.body.addView(Ui.insetDivider(activity, p, 0).apply {
            (layoutParams as LinearLayout.LayoutParams).setMargins(0, Ui.dp(activity, 6), 0, Ui.dp(activity, 6))
        })
        f.body.addView(Ui.row(activity, p, R.drawable.ic_shield, "Ad and tracker blocking", trailing = Ui.valueTrailing(activity, p, null)) {
            f.dialog.dismiss()
            onOpenShield()
        })
        f.body.addView(Ui.row(activity, p, R.drawable.ic_share, "Copy link") {
            val cm = activity.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            cm.setPrimaryClip(ClipData.newPlainText("URL", tab.url))
            Toast.makeText(activity, "Link copied", Toast.LENGTH_SHORT).show()
            f.dialog.dismiss()
        })
        f.dialog.show()
    }

    fun showShieldStatus(
        activity: Activity,
        adBlockEnabled: Boolean,
        blockedCount: Long,
        palette: BrowserPalette,
        onToggleAdBlock: (Boolean) -> Unit,
        onResetCount: () -> Unit = {}
    ) {
        val p = palette
        val f = BrowserListsSheet.frame(activity, p, "Ad and tracker blocking")

        val hero = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(Ui.dp(activity, 24), Ui.dp(activity, 8), Ui.dp(activity, 24), Ui.dp(activity, 16))
        }
        val count = Ui.text(activity, TextRole.DISPLAY, p.primaryText, blockedCount.toString())
        hero.addView(count)
        hero.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText,
            if (blockedCount == 1L) "request blocked on this tab" else "requests blocked on this tab").apply {
            setPadding(0, Ui.dp(activity, 4), 0, 0)
        })
        f.body.addView(hero)

        var enabled = adBlockEnabled
        val sw = Ui.switch(activity, p, enabled)
        f.body.addView(Ui.row(activity, p, R.drawable.ic_shield, "Block ads and trackers",
            "Nirvana checks each request against its filter list before downloading it, and hides ad slots on the page.",
            sw) {
            enabled = !enabled
            sw.isChecked = enabled
            onToggleAdBlock(enabled)
        })
        f.body.addView(Ui.row(activity, p, R.drawable.ic_refresh, "Reset the count") {
            onResetCount()
            count.text = "0"
        })
        f.dialog.show()
    }

    fun showAddShortcut(
        activity: Activity,
        prefillTitle: String = "",
        prefillUrl: String = "",
        onAdd: (title: String, normalizedUrl: String) -> Unit
    ) {
        val layout = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(Ui.dp(activity, 24), Ui.dp(activity, 4), Ui.dp(activity, 24), 0)
        }
        val etTitle = EditText(activity).apply {
            hint = "Name"
            setText(prefillTitle)
            setSingleLine()
            Type.apply(this, TextRole.BODY)
        }
        val etUrl = EditText(activity).apply {
            hint = "Web address"
            setText(prefillUrl)
            setSingleLine()
            inputType = InputType.TYPE_TEXT_VARIATION_URI or InputType.TYPE_CLASS_TEXT
            Type.apply(this, TextRole.BODY)
        }
        layout.addView(etTitle)
        layout.addView(etUrl)

        AlertDialog.Builder(activity)
            .setTitle("Add to start page")
            .setView(layout)
            .setPositiveButton("Add") { _, _ ->
                val rawUrl = etUrl.text.toString().trim()
                if (rawUrl.isEmpty()) {
                    Toast.makeText(activity, "Enter a web address", Toast.LENGTH_SHORT).show()
                    return@setPositiveButton
                }
                val finalUrl = if (rawUrl.contains("://")) rawUrl else "https://$rawUrl"
                val finalTitle = etTitle.text.toString().trim().ifEmpty { SiteIcons.hostOf(finalUrl) ?: finalUrl }
                onAdd(finalTitle, finalUrl)
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    fun showClearDataConfirm(activity: Activity, onConfirm: () -> Unit) {
        AlertDialog.Builder(activity)
            .setTitle("Clear browsing data?")
            .setMessage("This deletes your history, cookies, site storage and cached images. Bookmarks and shortcuts stay.")
            .setPositiveButton("Clear data") { _, _ -> onConfirm() }
            .setNegativeButton("Cancel", null)
            .show()
    }
}
