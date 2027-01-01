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
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole

/**
 * The browser menu: the current page (logo, title, address), five round quick actions, the
 * page view toggles as pill chips that fill with the accent when on, then a four-column grid
 * of tiles for everything else.
 */
object OverflowMenuSheet {

    data class State(
        val tab: BrowserTab,
        val canGoForward: Boolean,
        val isBookmarked: Boolean,
        val isLoading: Boolean,
        val forceDarkWeb: Boolean,
        val textZoomPercent: Int = 100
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
        fun onOpenDownloads()
        fun onFindInPage()
        fun onSaveAsPdf()
        fun onToggleDesktopMode()
        fun onToggleDarkWeb()
        fun onToggleReaderMode()
        fun onClearBrowsingData()
        /** Page text size changed from the menu, in percent (60 to 160). */
        fun onSetTextZoom(percent: Int) {}
        /** [anchor] is the tapped row, used as the origin of the settings opening animation. */
        fun onOpenSettings(anchor: View)
    }

    fun show(activity: Activity, state: State, palette: BrowserPalette, callbacks: Callbacks) {
        val p = palette
        val dialog = BottomSheetDialog(activity)
        val onPage = !state.tab.isOnHome
        fun dp(v: Int) = Ui.dp(activity, v)

        val root = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = Ui.rounded(p.surfaceBg, 0f).apply {
                val r = dp(28).toFloat()
                cornerRadii = floatArrayOf(r, r, r, r, 0f, 0f, 0f, 0f)
            }
            setPadding(0, dp(10), 0, dp(14))
        }
        root.addView(View(activity).apply {
            background = Ui.rounded(p.borderColor, dp(2).toFloat())
            layoutParams = LinearLayout.LayoutParams(dp(36), dp(4)).apply {
                gravity = Gravity.CENTER_HORIZONTAL
                bottomMargin = dp(12)
            }
        })

        // The page this menu acts on: its logo, title and address (or the start page).
        root.addView(pageHeader(activity, state, p))

        // Quick actions for the page on screen, as round buttons.
        val quick = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(dp(8), dp(4), dp(8), dp(12))
        }
        fun quickAction(icon: Int, label: String, enabled: Boolean, tint: Int = p.primaryText, filled: Boolean = false, onClick: () -> Unit) {
            val cell = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER_HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
                setPadding(0, dp(4), 0, dp(4))
                alpha = if (enabled) 1f else 0.38f
                contentDescription = label
                if (enabled) {
                    background = Ui.ripple(p, null, dp(18).toFloat())
                    Ui.pressScale(this)
                    isClickable = true
                    setOnClickListener {
                        dialog.dismiss()
                        onClick()
                    }
                }
            }
            val well = FrameLayout(activity).apply {
                background = Ui.oval(if (filled) p.accentSoftBg else p.controlBg)
                layoutParams = LinearLayout.LayoutParams(dp(50), dp(50))
            }
            well.addView(ImageView(activity).apply {
                setImageResource(icon)
                setColorFilter(tint)
                layoutParams = FrameLayout.LayoutParams(dp(22), dp(22), Gravity.CENTER)
            })
            cell.addView(well)
            cell.addView(Ui.text(activity, TextRole.CAPTION, p.secondaryText, label, 1).apply {
                gravity = Gravity.CENTER
                setPadding(0, dp(7), 0, 0)
            })
            quick.addView(cell)
        }
        quickAction(R.drawable.ic_forward, "Forward", state.canGoForward) { callbacks.onForward() }
        quickAction(
            if (state.isBookmarked) R.drawable.ic_star_filled else R.drawable.ic_star_outline,
            if (state.isBookmarked) "Saved" else "Bookmark",
            onPage,
            if (state.isBookmarked) p.accentColor else p.primaryText,
            filled = state.isBookmarked
        ) { callbacks.onToggleBookmark() }
        quickAction(R.drawable.ic_share, "Share", onPage) { callbacks.onShare() }
        quickAction(R.drawable.ic_pin, "Add to start", true) { callbacks.onPinToHome() }
        quickAction(
            if (state.isLoading) R.drawable.ic_stop else R.drawable.ic_refresh,
            if (state.isLoading) "Stop" else "Reload",
            onPage
        ) { callbacks.onReloadOrStop() }
        root.addView(quick)

        val body = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), 0, dp(16), 0)
        }

        // Page view toggles as pill chips that fill with the accent when on.
        val chips = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                .apply { bottomMargin = dp(14) }
        }
        fun chip(icon: Int, label: String, on: Boolean, enabled: Boolean, last: Boolean = false, onClick: () -> Unit) {
            val ink = if (on) p.onAccent else p.primaryText
            val c = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER
                layoutParams = LinearLayout.LayoutParams(0, dp(42), 1f).apply { if (!last) marginEnd = dp(8) }
                val r = dp(21).toFloat()
                background = Ui.ripple(
                    p,
                    if (on) Ui.rounded(p.accentColor, r) else Ui.rounded(p.controlBg, r, p.borderColor, maxOf(1, Ui.dp(activity, 0.7f))),
                    r
                )
                alpha = if (enabled) 1f else 0.38f
                isClickable = enabled
                if (enabled) Ui.pressScale(this)
                contentDescription = "$label: ${if (on) "on" else "off"}"
                if (enabled) {
                    setOnClickListener {
                        dialog.dismiss()
                        onClick()
                    }
                }
            }
            c.addView(ImageView(activity).apply {
                setImageResource(icon)
                setColorFilter(ink)
                layoutParams = LinearLayout.LayoutParams(dp(17), dp(17)).apply { marginEnd = dp(6) }
            })
            c.addView(Ui.text(activity, TextRole.LABEL, ink, label, 1))
            chips.addView(c)
        }
        chip(R.drawable.ic_reader, "Reader", state.tab.readerModeActive, onPage) { callbacks.onToggleReaderMode() }
        chip(R.drawable.ic_desktop, "Desktop", state.tab.desktopMode, true) { callbacks.onToggleDesktopMode() }
        chip(R.drawable.ic_dark_mode, "Dark pages", state.forceDarkWeb, true, last = true) { callbacks.onToggleDarkWeb() }
        body.addView(chips)

        // Page text size, changed in place: the sheet stays open so the page can be watched.
        var zoom = state.textZoomPercent
        val zoomRow = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = Ui.rounded(p.controlBg, dp(21).toFloat())
            setPadding(dp(14), dp(4), dp(4), dp(4))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(46)).apply { bottomMargin = dp(12) }
        }
        zoomRow.addView(ImageView(activity).apply {
            setImageResource(R.drawable.ic_text_size)
            setColorFilter(p.primaryText)
            layoutParams = LinearLayout.LayoutParams(dp(18), dp(18)).apply { marginEnd = dp(8) }
        })
        zoomRow.addView(Ui.text(activity, TextRole.LABEL, p.primaryText, "Text size", 1).apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        val zoomValue = Ui.text(activity, TextRole.BODY_STRONG, p.primaryText, "$zoom%", 1).apply {
            gravity = Gravity.CENTER
            minWidth = dp(56)
            contentDescription = "Text size $zoom percent. Tap for 100 percent."
        }
        fun stepButton(icon: Int, label: String, delta: Int) = ImageView(activity).apply {
            setImageResource(icon)
            setColorFilter(p.accentColor)
            val pad = dp(9)
            setPadding(pad, pad, pad, pad)
            layoutParams = LinearLayout.LayoutParams(dp(38), dp(38))
            background = Ui.ripple(p, Ui.oval(p.surfaceBg), dp(19).toFloat())
            contentDescription = label
            Ui.pressScale(this, 0.88f)
            setOnClickListener {
                val next = (zoom + delta).coerceIn(60, 160)
                if (next == zoom) return@setOnClickListener
                zoom = next
                zoomValue.text = "$zoom%"
                zoomValue.contentDescription = "Text size $zoom percent. Tap for 100 percent."
                callbacks.onSetTextZoom(zoom)
            }
        }
        zoomValue.setOnClickListener {
            if (zoom == 100) return@setOnClickListener
            zoom = 100
            zoomValue.text = "100%"
            callbacks.onSetTextZoom(100)
        }
        zoomRow.addView(stepButton(R.drawable.ic_minus, "Smaller text", -10))
        zoomRow.addView(zoomValue)
        zoomRow.addView(stepButton(R.drawable.ic_add, "Bigger text", 10))
        if (onPage) body.addView(zoomRow)

        // Everything else as a four-column grid of tiles.
        class Tile(val icon: Int, val label: String, val enabled: Boolean, val tint: Int?, val onClick: (View) -> Unit)
        val tiles = listOf(
            Tile(R.drawable.ic_add, "New tab", true, null) { callbacks.onNewTab() },
            Tile(R.drawable.ic_incognito, "Private tab", true, null) { callbacks.onNewPrivateTab() },
            Tile(R.drawable.ic_bookmarks, "Bookmarks", true, null) { callbacks.onOpenBookmarks() },
            Tile(R.drawable.ic_history, "History", true, null) { callbacks.onOpenHistory() },
            Tile(R.drawable.ic_download, "Downloads", true, null) { callbacks.onOpenDownloads() },
            Tile(R.drawable.ic_search, "Find", onPage, null) { callbacks.onFindInPage() },
            Tile(R.drawable.ic_save_pdf, "Save PDF", onPage, null) { callbacks.onSaveAsPdf() },
            Tile(R.drawable.ic_settings, "Settings", true, null) { anchor -> callbacks.onOpenSettings(anchor) }
        )
        val grid = LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL }
        for (rowStart in tiles.indices step 4) {
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                    .apply { bottomMargin = dp(8) }
            }
            for (i in rowStart until minOf(rowStart + 4, tiles.size)) {
                val t = tiles[i]
                val cell = LinearLayout(activity).apply {
                    orientation = LinearLayout.VERTICAL
                    gravity = Gravity.CENTER_HORIZONTAL
                    layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                        if (i % 4 != 3) marginEnd = dp(8)
                    }
                    val r = dp(20).toFloat()
                    background = Ui.ripple(p, Ui.rounded(p.controlBg, r), r)
                    setPadding(dp(4), dp(14), dp(4), dp(12))
                    alpha = if (t.enabled) 1f else 0.38f
                    contentDescription = t.label
                    isClickable = t.enabled
                }
                if (t.enabled) {
                    Ui.pressScale(cell)
                    cell.setOnClickListener {
                        t.onClick(cell)
                        dialog.dismiss()
                    }
                }
                cell.addView(ImageView(activity).apply {
                    setImageResource(t.icon)
                    setColorFilter(t.tint ?: p.primaryText)
                    layoutParams = LinearLayout.LayoutParams(dp(24), dp(24))
                })
                cell.addView(Ui.text(activity, TextRole.CAPTION, t.tint ?: p.primaryText, t.label, 1).apply {
                    gravity = Gravity.CENTER
                    setPadding(0, dp(8), 0, 0)
                })
                row.addView(cell)
            }
            grid.addView(row)
        }
        body.addView(grid)

        // Clearing data sits apart from the everyday tiles, as one red full-width row.
        val clear = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            val r = dp(18).toFloat()
            background = Ui.ripple(p, Ui.rounded(0, r, p.borderColor, dp(1)), r)
            setPadding(dp(12), dp(12), dp(12), dp(12))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                .apply { topMargin = dp(2) }
            contentDescription = "Clear browsing data"
            addView(ImageView(activity).apply {
                setImageResource(R.drawable.ic_trash)
                setColorFilter(p.dangerColor)
                layoutParams = LinearLayout.LayoutParams(dp(18), dp(18)).apply { marginEnd = dp(8) }
            })
            addView(Ui.text(activity, TextRole.LABEL, p.dangerColor, "Clear browsing data", 1))
            setOnClickListener {
                callbacks.onClearBrowsingData()
                dialog.dismiss()
            }
        }
        Ui.pressScale(clear, 0.97f)
        body.addView(clear)

        root.addView(ScrollView(activity).apply {
            isVerticalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_NEVER
            addView(body)
        })

        dialog.setContentView(root)
        dialog.setOnShowListener {
            dialog.findViewById<View>(com.google.android.material.R.id.design_bottom_sheet)?.let { sheet ->
                sheet.setBackgroundColor(Color.TRANSPARENT)
                val behavior = BottomSheetBehavior.from(sheet)
                behavior.skipCollapsed = true
                behavior.state = BottomSheetBehavior.STATE_EXPANDED
            }
            // The quick actions, chips and tiles settle in one after another as the sheet rises.
            val cells = mutableListOf<View>()
            for (i in 0 until quick.childCount) cells += quick.getChildAt(i)
            for (i in 0 until chips.childCount) cells += chips.getChildAt(i)
            if (zoomRow.parent != null) cells += zoomRow
            for (r in 0 until grid.childCount) {
                val row = grid.getChildAt(r) as? ViewGroup ?: continue
                for (i in 0 until row.childCount) cells += row.getChildAt(i)
            }
            cells += clear
            val rise = dp(10).toFloat()
            for ((i, v) in cells.withIndex()) {
                val target = v.alpha
                v.alpha = 0f
                v.translationY = rise
                v.animate().alpha(target).translationY(0f).setStartDelay(60L + 16L * i).setDuration(260)
                    .setInterpolator(android.view.animation.DecelerateInterpolator(2f)).start()
            }
        }
        dialog.window?.let { Ui.setSystemBarColors(it, status = null, navigation = p.surfaceBg) }
        dialog.show()
    }

    /** Logo, title and host of the current page, or the start page's emblem. */
    private fun pageHeader(activity: Activity, state: State, p: BrowserPalette): View {
        fun dp(v: Int) = Ui.dp(activity, v)
        val tab = state.tab
        val row = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(20), dp(2), dp(20), dp(12))
        }
        val well = FrameLayout(activity).apply {
            background = Ui.rounded(p.controlBg, dp(14).toFloat())
            layoutParams = LinearLayout.LayoutParams(dp(44), dp(44)).apply { marginEnd = dp(14) }
        }
        val logo = ImageView(activity).apply {
            layoutParams = FrameLayout.LayoutParams(dp(24), dp(24), Gravity.CENTER)
        }
        val title: String
        val sub: String
        if (tab.isOnHome) {
            if (tab.isIncognito) {
                logo.setImageResource(R.drawable.ic_incognito)
                logo.setColorFilter(p.accentColor)
            } else {
                logo.setImageResource(R.drawable.ic_nirvana_emblem)
            }
            title = if (tab.isIncognito) "Private tab" else "Start page"
            sub = if (tab.isIncognito) "Nothing from this tab is kept" else "Nirvana"
        } else {
            val host = SiteIcons.hostOf(tab.url)
            title = tab.title.ifBlank { host ?: tab.url }
            sub = host ?: tab.url
            SiteIcons.bind(logo, tab.url, null, title, p, fetch = false)
        }
        well.addView(logo)
        row.addView(well)
        val col = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        col.addView(Ui.text(activity, TextRole.BODY_STRONG, p.primaryText, title, 1))
        col.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, sub, 1).apply {
            setPadding(0, dp(2), 0, 0)
        })
        row.addView(col)
        if (!tab.isOnHome) {
            val secure = tab.url.startsWith("https://")
            row.addView(ImageView(activity).apply {
                setImageResource(if (secure) R.drawable.ic_lock else R.drawable.ic_lock_open)
                setColorFilter(if (secure) p.shieldColor else p.dangerColor)
                contentDescription = if (secure) "Secure connection" else "Connection is not secure"
                layoutParams = LinearLayout.LayoutParams(dp(18), dp(18)).apply { marginStart = dp(10) }
            })
        }
        return row
    }
}
