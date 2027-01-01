package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.content.Context
import android.view.Gravity
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import androidx.core.content.edit
import com.nirvana.browser.R
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole

/**
 * "What's new": shown once after an update that changes the app's look, so the changes are
 * found rather than missed. Bump [EDITION] with the next set of visible changes.
 */
object WhatsNewSheet {

    /** The set of changes the sheet describes; it shows once per edition. */
    const val EDITION = 2
    private const val PREFS = "nirvana_ui"
    private const val KEY = "whats_new_seen"

    class Item(val icon: Int, val well: Int, val title: String, val body: String)

    fun items(): List<Item> = listOf(
        Item(R.drawable.ic_sparkle_search, Ui.Wells.PINK, "Pick your colour",
            "Settings, Appearance: six accent colours. Bars, buttons, dialogs and the start page follow it."),
        Item(R.drawable.ic_download, Ui.Wells.TEAL, "Downloads in the menu",
            "Every file you saved, with live progress, ready to open with a tap."),
        Item(R.drawable.ic_copy, Ui.Wells.GREEN, "A smarter address bar",
            "Tap it to copy or share the page you're on, paste and go, or jump back to a recent site."),
        Item(R.drawable.ic_undo, Ui.Wells.ORANGE, "Undo a closed tab",
            "Closed one by mistake? Tap Undo, or Reopen closed tab in the tab switcher."),
        Item(R.drawable.ic_arrow_up, Ui.Wells.BLUE, "Back to top",
            "Deep in a long page, scroll up a little and a round button glides you to the top."),
        Item(R.drawable.ic_home, Ui.Wells.INDIGO, "A new start page",
            "Soft moving colours, a greeting, raised shortcuts and Jump back in to your recent pages."),
        Item(R.drawable.ic_refresh, Ui.Wells.GREEN, "Pull down to reload",
            "At the top of any page, pull down and let go."),
        Item(R.drawable.ic_grid, Ui.Wells.VIOLET, "Tabs you can swipe away",
            "Swipe a tab card sideways to close it, and switch between normal and private tabs."),
        Item(R.drawable.ic_share, Ui.Wells.BLUE, "Long-press any link",
            "Open it in a new or private tab, copy it, share it or add it to your start page."),
        Item(R.drawable.ic_more, Ui.Wells.SLATE, "A quicker menu",
            "Everything in one grid, with Reader, Desktop and Dark pages as one-tap switches.")
    )

    fun shouldShow(context: Context): Boolean =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getInt(KEY, 0) < EDITION

    private fun markSeen(context: Context) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit { putInt(KEY, EDITION) }
    }

    fun show(activity: Activity, palette: BrowserPalette) {
        val p = palette
        fun dp(v: Int) = Ui.dp(activity, v)
        val f = BrowserListsSheet.frame(activity, p, "What's new in Nirvana", fullHeight = true)
        markSeen(activity)
        for (item in items()) {
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.TOP
                setPadding(dp(20), dp(10), dp(20), dp(10))
            }
            row.addView(FrameLayout(activity).apply {
                background = Ui.rounded(item.well, dp(12).toFloat())
                layoutParams = LinearLayout.LayoutParams(dp(40), dp(40)).apply { marginEnd = dp(16) }
                addView(ImageView(activity).apply {
                    setImageResource(item.icon)
                    setColorFilter(android.graphics.Color.WHITE)
                    layoutParams = FrameLayout.LayoutParams(dp(20), dp(20), Gravity.CENTER)
                })
            })
            val col = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            }
            col.addView(Ui.text(activity, TextRole.BODY_STRONG, p.primaryText, item.title))
            col.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, item.body).apply {
                setPadding(0, dp(3), 0, 0)
                setLineSpacing(0f, 1.15f)
            })
            row.addView(col)
            f.body.addView(row)
        }
        val radius = dp(26).toFloat()
        f.body.addView(Ui.text(activity, TextRole.BODY_STRONG, p.onAccent, "Got it").apply {
            gravity = Gravity.CENTER
            background = Ui.ripple(p, Ui.accentGradient(p, radius), radius)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(52)).apply {
                setMargins(dp(16), dp(14), dp(16), dp(6))
            }
            isClickable = true
            setOnClickListener { f.dialog.dismiss() }
        })
        f.dialog.show()
    }
}
