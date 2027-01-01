package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.view.Gravity
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import com.nirvana.browser.R
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole

/**
 * What a long press on a link or a picture offers: the link's site and address on top,
 * then open it in a new or private tab, copy it, copy its text, share it, or add it to the
 * start page; for a picture (also one inside a link), save it to Downloads, open it in a
 * new tab, or copy its address.
 */
object LinkActionsSheet {

    interface Callbacks {
        fun onOpenInNewTab(url: String)
        fun onOpenInPrivateTab(url: String)
        fun onCopyLink(url: String)
        fun onCopyText(text: String)
        fun onShareLink(url: String, text: String?)
        fun onAddToStart(url: String, text: String?)
        fun onSaveImage(url: String)
        fun onOpenImage(url: String)
        fun onCopyImageAddress(url: String)
    }

    fun show(activity: Activity, url: String?, text: String?, image: String?, palette: BrowserPalette, callbacks: Callbacks) {
        val p = palette
        fun dp(v: Int) = Ui.dp(activity, v)
        // A picture with no link: the sheet is about the picture.
        val shown = url ?: image ?: return
        val host = SiteIcons.hostOf(shown) ?: if (shown.startsWith("data:", ignoreCase = true)) "Image" else shown
        val label = text?.trim()?.replace(Regex("\\s+"), " ")?.takeIf { it.isNotEmpty() && url != null }
        val f = BrowserListsSheet.frame(activity, p, label?.take(80) ?: if (url == null) "Image" else host)

        // The link's site and full address.
        val head = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(20), 0, dp(20), dp(10))
        }
        val tile = FrameLayout(activity).apply {
            background = Ui.rounded(p.controlBg, dp(12).toFloat())
            layoutParams = LinearLayout.LayoutParams(dp(40), dp(40)).apply { marginEnd = dp(14) }
        }
        val logo = ImageView(activity).apply {
            layoutParams = FrameLayout.LayoutParams(dp(22), dp(22), Gravity.CENTER)
        }
        SiteIcons.bind(logo, shown, null, host, p, fetch = false)
        tile.addView(logo)
        head.addView(tile)
        // A data: picture's address is its whole file: show only its start.
        val address = if (shown.startsWith("data:", ignoreCase = true)) shown.substringBefore(',') else shown
        head.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, address, 2).apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        f.body.addView(head)
        f.body.addView(Ui.insetDivider(activity, p, 0))

        fun action(icon: Int, title: String, well: Int, run: () -> Unit) {
            val row = Ui.row(activity, p, icon, title, iconWell = well) {
                f.dialog.dismiss()
                run()
            }
            row.setPadding(dp(20), row.paddingTop, dp(20), row.paddingBottom)
            f.body.addView(row)
        }
        if (url != null) {
            action(R.drawable.ic_add, "Open in new tab", Ui.Wells.INDIGO) { callbacks.onOpenInNewTab(url) }
            action(R.drawable.ic_incognito, "Open in private tab", Ui.Wells.VIOLET) { callbacks.onOpenInPrivateTab(url) }
            action(R.drawable.ic_copy, "Copy link", Ui.Wells.BLUE) { callbacks.onCopyLink(url) }
            if (label != null) {
                action(R.drawable.ic_copy, "Copy link text", Ui.Wells.TEAL) { callbacks.onCopyText(label) }
            }
            action(R.drawable.ic_share, "Share link", Ui.Wells.GREEN) { callbacks.onShareLink(url, label) }
            action(R.drawable.ic_pin, "Add to start page", Ui.Wells.ORANGE) { callbacks.onAddToStart(url, label) }
        }
        if (image != null) {
            if (url != null) f.body.addView(Ui.insetDivider(activity, p, 0))
            action(R.drawable.ic_download, "Save image", Ui.Wells.GREEN) { callbacks.onSaveImage(image) }
            if (!image.startsWith("blob:", ignoreCase = true)) {
                action(R.drawable.ic_image, "Open image in new tab", Ui.Wells.INDIGO) { callbacks.onOpenImage(image) }
            }
            if (!image.startsWith("data:", ignoreCase = true) && !image.startsWith("blob:", ignoreCase = true)) {
                action(R.drawable.ic_copy, "Copy image address", Ui.Wells.BLUE) { callbacks.onCopyImageAddress(image) }
            }
        }
        f.dialog.show()
    }
}
