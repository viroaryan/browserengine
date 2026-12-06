package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.graphics.Color
import android.graphics.Typeface
import android.view.Gravity
import android.view.View
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.content.ContextCompat
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.ui.chrome.DrawableFactory
import com.nirvana.browser.ui.theme.BrowserPalette

/**
 * Modular Chrome/Firefox-style three-dot Overflow Action Menu bottom sheet.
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
        fun onToggleDesktopMode()
        fun onToggleDarkWeb()
        fun onToggleReaderMode()
        fun onClearBrowsingData()
        fun onOpenSettings()
    }

    fun show(
        activity: Activity,
        state: State,
        palette: BrowserPalette,
        callbacks: Callbacks
    ) {
        val dialog = BottomSheetDialog(activity)
        val view = activity.layoutInflater.inflate(R.layout.sheet_overflow_menu, null)
        view.findViewById<View>(R.id.menuSheetRoot)?.background =
            DrawableFactory.topRoundedBox(activity, palette.surfaceBg, 22f)
        dialog.setOnShowListener {
            dialog.findViewById<View>(com.google.android.material.R.id.design_bottom_sheet)
                ?.setBackgroundColor(Color.TRANSPARENT)
        }

        val btnForward = view.findViewById<ImageButton>(R.id.sheetBtnForward)
        val btnBm = view.findViewById<ImageButton>(R.id.sheetBtnBookmark)
        val btnShare = view.findViewById<ImageButton>(R.id.sheetBtnShare)
        val btnPin = view.findViewById<ImageButton>(R.id.sheetBtnPinHome)
        val btnReload = view.findViewById<ImageButton>(R.id.sheetBtnReload)

        btnForward.isEnabled = state.canGoForward
        btnForward.alpha = if (state.canGoForward) 1.0f else 0.32f
        btnForward.setColorFilter(palette.primaryText)
        btnForward.setOnClickListener {
            dialog.dismiss()
            callbacks.onForward()
        }

        btnBm.setImageResource(
            if (state.isBookmarked) R.drawable.ic_star_filled else R.drawable.ic_star_outline
        )
        btnBm.setColorFilter(if (state.isBookmarked) palette.accentColor else palette.primaryText)
        btnBm.setOnClickListener {
            dialog.dismiss()
            if (state.tab.isOnHome) callbacks.onOpenBookmarks() else callbacks.onToggleBookmark()
        }

        btnShare.setColorFilter(palette.primaryText)
        btnShare.isEnabled = !state.tab.isOnHome
        btnShare.alpha = if (state.tab.isOnHome) 0.32f else 1.0f
        btnShare.setOnClickListener {
            dialog.dismiss()
            callbacks.onShare()
        }

        btnPin.setColorFilter(palette.primaryText)
        btnPin.setOnClickListener {
            dialog.dismiss()
            callbacks.onPinToHome()
        }

        btnReload.setImageResource(if (state.isLoading) R.drawable.ic_stop else R.drawable.ic_refresh)
        btnReload.setColorFilter(palette.primaryText)
        btnReload.setOnClickListener {
            dialog.dismiss()
            callbacks.onReloadOrStop()
        }

        val container = view.findViewById<LinearLayout>(R.id.menuItemsContainer)
        fun addRow(
            iconRes: Int,
            title: String,
            statusTag: String? = null,
            activeTag: Boolean = false,
            enabled: Boolean = true,
            onClick: () -> Unit
        ) {
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(
                    DrawableFactory.dp(activity, 20),
                    DrawableFactory.dp(activity, 13),
                    DrawableFactory.dp(activity, 20),
                    DrawableFactory.dp(activity, 13)
                )
                isClickable = enabled
                isFocusable = enabled
                alpha = if (enabled) 1f else 0.4f
                if (enabled) {
                    val tv = android.util.TypedValue()
                    if (activity.theme.resolveAttribute(
                            android.R.attr.selectableItemBackground,
                            tv,
                            true
                        )
                    ) {
                        setBackgroundResource(tv.resourceId)
                    }
                    setOnClickListener {
                        dialog.dismiss()
                        onClick()
                    }
                }
            }

            val icon = ImageView(activity).apply {
                setImageDrawable(ContextCompat.getDrawable(activity, iconRes))
                setColorFilter(if (activeTag) palette.accentColor else palette.primaryText)
                layoutParams = LinearLayout.LayoutParams(
                    DrawableFactory.dp(activity, 21),
                    DrawableFactory.dp(activity, 21)
                )
            }
            val label = TextView(activity).apply {
                text = title
                textSize = 15f
                setTextColor(palette.primaryText)
                layoutParams = LinearLayout.LayoutParams(
                    0,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    1f
                ).apply { marginStart = DrawableFactory.dp(activity, 16) }
            }
            row.addView(icon)
            row.addView(label)

            if (statusTag != null) {
                val chip = TextView(activity).apply {
                    text = statusTag
                    textSize = 11.5f
                    typeface = Typeface.DEFAULT_BOLD
                    setTextColor(if (activeTag) Color.WHITE else palette.secondaryText)
                    background = if (activeTag) {
                        DrawableFactory.filledBox(activity, palette.accentColor, 12f)
                    } else {
                        DrawableFactory.strokeBox(
                            activity,
                            palette.controlBg,
                            palette.borderColor,
                            12f
                        )
                    }
                    setPadding(
                        DrawableFactory.dp(activity, 10),
                        DrawableFactory.dp(activity, 3),
                        DrawableFactory.dp(activity, 10),
                        DrawableFactory.dp(activity, 3)
                    )
                }
                row.addView(chip)
            }
            container.addView(row)
        }

        addRow(R.drawable.ic_add, "New Tab") { callbacks.onNewTab() }
        addRow(R.drawable.ic_incognito, "New Private Tab") { callbacks.onNewPrivateTab() }
        addRow(R.drawable.ic_bookmarks, "Bookmarks") { callbacks.onOpenBookmarks() }
        addRow(R.drawable.ic_history, "History") { callbacks.onOpenHistory() }
        addRow(R.drawable.ic_search, "Find in Page", enabled = !state.tab.isOnHome) {
            callbacks.onFindInPage()
        }
        addRow(
            R.drawable.ic_desktop,
            "Desktop Site",
            statusTag = if (state.tab.desktopMode) "On" else "Off",
            activeTag = state.tab.desktopMode
        ) { callbacks.onToggleDesktopMode() }
        addRow(
            R.drawable.ic_dark_mode,
            "Dark Web Pages",
            statusTag = if (state.forceDarkWeb) "On" else "Off",
            activeTag = state.forceDarkWeb
        ) { callbacks.onToggleDarkWeb() }
        addRow(
            R.drawable.ic_reader,
            "Reader View",
            statusTag = if (state.tab.readerModeActive) "On" else "Off",
            activeTag = state.tab.readerModeActive,
            enabled = !state.tab.isOnHome
        ) { callbacks.onToggleReaderMode() }
        addRow(R.drawable.ic_trash, "Clear Browsing Data") { callbacks.onClearBrowsingData() }
        addRow(R.drawable.ic_settings, "Settings") { callbacks.onOpenSettings() }

        dialog.setContentView(view)
        dialog.show()
    }
}
