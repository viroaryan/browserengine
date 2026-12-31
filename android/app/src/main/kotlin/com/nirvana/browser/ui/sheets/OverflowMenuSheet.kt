package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.graphics.Color
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import com.google.android.material.bottomsheet.BottomSheetBehavior
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole

/**
 * The browser menu: five labelled quick actions for the current page, then the full list.
 * Toggles show a real switch so their state is readable at a glance.
 */
object OverflowMenuSheet {

    data class State(
        val tab: BrowserTab,
        val canGoForward: Boolean,
        val isBookmarked: Boolean,
        val isLoading: Boolean,
        val forceDarkWeb: Boolean
    )

    interface Callbacks {
        fun onForward()
        fun onToggleBookmark()
        fun onShare()
        fun onPinToHome()
        fun onReloadOrStop()
        fun onNewTab()
        fun onNewPrivateTab()
        fun onOpenBookmarks()
        fun onOpenHistory()
        fun onFindInPage()
        fun onSaveAsPdf()
        fun onToggleDesktopMode()
        fun onToggleDarkWeb()
        fun onToggleReaderMode()
        fun onClearBrowsingData()
        /** [anchor] is the tapped row, used as the origin of the settings opening animation. */
        fun onOpenSettings(anchor: View)
    }

    fun show(activity: Activity, state: State, palette: BrowserPalette, callbacks: Callbacks) {
        val p = palette
        val dialog = BottomSheetDialog(activity)
        val onPage = !state.tab.isOnHome

        val root = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = Ui.rounded(p.surfaceBg, 0f).apply {
                val r = Ui.dp(activity, 28).toFloat()
                cornerRadii = floatArrayOf(r, r, r, r, 0f, 0f, 0f, 0f)
            }
            setPadding(0, Ui.dp(activity, 10), 0, Ui.dp(activity, 12))
        }
        root.addView(View(activity).apply {
            background = Ui.rounded(p.borderColor, Ui.dp(activity, 2).toFloat())
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 32), Ui.dp(activity, 4)).apply {
                gravity = Gravity.CENTER_HORIZONTAL
                bottomMargin = Ui.dp(activity, 14)
            }
        })

        // Quick actions for the page on screen.
        val quick = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(Ui.dp(activity, 8), 0, Ui.dp(activity, 8), Ui.dp(activity, 10))
        }
        fun quickAction(icon: Int, label: String, enabled: Boolean, tint: Int = p.primaryText, onClick: () -> Unit) {
            val cell = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER_HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
                setPadding(0, Ui.dp(activity, 6), 0, Ui.dp(activity, 6))
                alpha = if (enabled) 1f else 0.38f
                contentDescription = label
                if (enabled) {
                    background = Ui.ripple(p, null, Ui.dp(activity, 16).toFloat())
                    isClickable = true
                    setOnClickListener {
                        dialog.dismiss()
                        onClick()
                    }
                }
            }
            val well = FrameLayout(activity).apply {
                background = Ui.rounded(p.controlBg, Ui.dp(activity, 16).toFloat())
                layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 52), Ui.dp(activity, 44))
            }
            well.addView(ImageView(activity).apply {
                setImageResource(icon)
                setColorFilter(tint)
                layoutParams = FrameLayout.LayoutParams(Ui.dp(activity, 22), Ui.dp(activity, 22), Gravity.CENTER)
            })
            cell.addView(well)
            cell.addView(Ui.text(activity, TextRole.CAPTION, p.secondaryText, label, 1).apply {
                gravity = Gravity.CENTER
                setPadding(0, Ui.dp(activity, 7), 0, 0)
            })
            quick.addView(cell)
        }
        quickAction(R.drawable.ic_forward, "Forward", state.canGoForward) { callbacks.onForward() }
        quickAction(
            if (state.isBookmarked) R.drawable.ic_star_filled else R.drawable.ic_star_outline,
            if (state.isBookmarked) "Saved" else "Bookmark",
            onPage,
            if (state.isBookmarked) p.accentColor else p.primaryText
        ) { callbacks.onToggleBookmark() }
        quickAction(R.drawable.ic_share, "Share", onPage) { callbacks.onShare() }
        quickAction(R.drawable.ic_pin, "Add to start", true) { callbacks.onPinToHome() }
        quickAction(
            if (state.isLoading) R.drawable.ic_stop else R.drawable.ic_refresh,
            if (state.isLoading) "Stop" else "Reload",
            onPage
        ) { callbacks.onReloadOrStop() }
        root.addView(quick)
        root.addView(Ui.insetDivider(activity, p, 0))

        val list = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, Ui.dp(activity, 6), 0, 0)
        }
        fun item(icon: Int, title: String, enabled: Boolean = true, onClick: (View) -> Unit) {
            var rowRef: View? = null
            val row = Ui.row(activity, p, icon, title, enabled = enabled) {
                val anchor = rowRef ?: return@row
                onClick(anchor)
                dialog.dismiss()
            }
            row.minimumHeight = Ui.dp(activity, 52)
            row.setPadding(Ui.dp(activity, 20), row.paddingTop, Ui.dp(activity, 20), row.paddingBottom)
            rowRef = row
            list.addView(row)
        }
        fun toggle(icon: Int, title: String, on: Boolean, enabled: Boolean = true, onClick: () -> Unit) {
            val sw = Ui.switch(activity, p, on)
            val row = Ui.row(activity, p, icon, title, trailing = sw, enabled = enabled) {
                sw.isChecked = !on
                // Let the switch finish moving before the sheet slides away.
                sw.postDelayed({
                    dialog.dismiss()
                    onClick()
                }, 160)
            }
            row.minimumHeight = Ui.dp(activity, 52)
            row.setPadding(Ui.dp(activity, 20), row.paddingTop, Ui.dp(activity, 16), row.paddingBottom)
            list.addView(row)
        }

        item(R.drawable.ic_add, "New tab") { callbacks.onNewTab() }
        item(R.drawable.ic_incognito, "New private tab") { callbacks.onNewPrivateTab() }
        item(R.drawable.ic_bookmarks, "Bookmarks") { callbacks.onOpenBookmarks() }
        item(R.drawable.ic_history, "History") { callbacks.onOpenHistory() }
        item(R.drawable.ic_search, "Find in page", enabled = onPage) { callbacks.onFindInPage() }
        item(R.drawable.ic_save_pdf, "Save as PDF", enabled = onPage) { callbacks.onSaveAsPdf() }
        toggle(R.drawable.ic_reader, "Reader view", state.tab.readerModeActive, enabled = onPage) {
            callbacks.onToggleReaderMode()
        }
        toggle(R.drawable.ic_desktop, "Desktop site", state.tab.desktopMode) { callbacks.onToggleDesktopMode() }
        toggle(R.drawable.ic_dark_mode, "Dark web pages", state.forceDarkWeb) { callbacks.onToggleDarkWeb() }
        list.addView(Ui.insetDivider(activity, p, 0).apply {
            (layoutParams as LinearLayout.LayoutParams).setMargins(0, Ui.dp(activity, 6), 0, Ui.dp(activity, 6))
        })
        item(R.drawable.ic_trash, "Clear browsing data") { callbacks.onClearBrowsingData() }
        item(R.drawable.ic_settings, "Settings") { anchor -> callbacks.onOpenSettings(anchor) }

        root.addView(ScrollView(activity).apply {
            isVerticalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_NEVER
            addView(list)
        })

        dialog.setContentView(root)
        dialog.setOnShowListener {
            dialog.findViewById<View>(com.google.android.material.R.id.design_bottom_sheet)?.let { sheet ->
                sheet.setBackgroundColor(Color.TRANSPARENT)
                val behavior = BottomSheetBehavior.from(sheet)
                behavior.skipCollapsed = true
                behavior.state = BottomSheetBehavior.STATE_EXPANDED
            }
        }
        dialog.window?.let { Ui.setSystemBarColors(it, status = null, navigation = p.surfaceBg) }
        dialog.show()
    }
}
