package com.nirvana.browser.ui.tabs

import android.app.Activity
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.sheets.BrowserListsSheet
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.BrowserTheme
import com.nirvana.browser.ui.theme.TextRole

/**
 * Tab switcher: two columns of cards with a live page thumbnail, site logo and title.
 * Private tabs keep their violet-graphite card in every theme.
 */
object TabSwitcherSheet {

    interface Callbacks {
        fun onSwitchTab(index: Int)
        fun onCloseTab(index: Int)
        fun onNewTab(isIncognito: Boolean)

        /** A card was swiped away and its tab closed; the switcher can be shown again. */
        fun onSwipedClosed() {}

        /** Reopen closed tab was tapped. */
        fun onReopenClosed() {}

        /** Close all was confirmed for the normal ([isIncognito] false) or private side. */
        fun onCloseAll(isIncognito: Boolean) {}
    }

    fun show(
        activity: Activity,
        tabs: List<BrowserTab>,
        activeIndex: Int,
        palette: BrowserPalette,
        callbacks: Callbacks,
        closedTitle: String? = null
    ) {
        val title = if (tabs.size == 1) "1 tab" else "${tabs.size} tabs"
        val f = BrowserListsSheet.frame(activity, palette, title, fullHeight = tabs.size > 2)
        val privateCount = tabs.count { it.isIncognito }
        var showPrivate = tabs.getOrNull(activeIndex)?.isIncognito == true
        fun dp(v: Int) = Ui.dp(activity, v)

        // Normal and private tabs on two sides of a segmented switch, like other browsers.
        val segTrack = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            background = Ui.rounded(palette.controlBg, dp(22).toFloat())
            setPadding(dp(4), dp(4), dp(4), dp(4))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(46)).apply {
                setMargins(dp(16), 0, dp(16), dp(12))
            }
        }
        f.body.addView(segTrack)

        // The last closed tab, one tap from coming back.
        val reopen = if (closedTitle == null) null else LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            val r = dp(18).toFloat()
            background = Ui.ripple(palette, Ui.rounded(palette.accentSoftBg, r), r)
            setPadding(dp(14), dp(10), dp(14), dp(10))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                setMargins(dp(16), 0, dp(16), dp(12))
            }
            contentDescription = "Reopen closed tab, $closedTitle"
            addView(ImageView(activity).apply {
                setImageResource(R.drawable.ic_undo)
                setColorFilter(palette.accentColor)
                layoutParams = LinearLayout.LayoutParams(dp(18), dp(18)).apply { marginEnd = dp(10) }
            })
            addView(Ui.text(activity, TextRole.BODY_STRONG, palette.accentColor, "Reopen closed tab", 1))
            addView(Ui.text(activity, TextRole.SUPPORTING, palette.secondaryText, closedTitle, 1).apply {
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = dp(10) }
                ellipsize = android.text.TextUtils.TruncateAt.END
            })
            setOnClickListener {
                f.dialog.dismiss()
                callbacks.onReopenClosed()
            }
        }
        reopen?.let {
            Ui.pressScale(it, 0.97f)
            f.body.addView(it)
        }

        val gap = dp(12)
        val grid = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(2), dp(16), 0)
            // Cards cast shadows past their rows.
            clipChildren = false
            clipToPadding = false
        }
        f.body.addView(grid)

        val radius = dp(26).toFloat()
        val newTabLabel = Ui.text(activity, TextRole.BODY_STRONG, palette.onAccent, "New tab")
        // New tab: a gradient pill with a plus, the one primary action of the sheet.
        val newTab = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            background = Ui.ripple(palette, Ui.accentGradient(palette, radius), radius)
            elevation = dp(4).toFloat()
            Ui.tintShadow(this, palette)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(52)).apply {
                setMargins(dp(16), dp(8), dp(16), dp(6))
            }
            isClickable = true
            setOnClickListener {
                f.dialog.dismiss()
                callbacks.onNewTab(showPrivate)
            }
            addView(ImageView(activity).apply {
                setImageResource(R.drawable.ic_add)
                setColorFilter(palette.onAccent)
                layoutParams = LinearLayout.LayoutParams(dp(20), dp(20)).apply { marginEnd = dp(8) }
            })
            addView(newTabLabel)
        }
        Ui.pressScale(newTab, 0.97f)
        f.body.addView(newTab)

        lateinit var render: () -> Unit
        fun segment(label: String, count: Int, icon: Int, isPrivate: Boolean): View {
            val selected = showPrivate == isPrivate
            val ink = if (selected) palette.primaryText else palette.secondaryText
            return LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f)
                if (selected) {
                    background = Ui.rounded(if (palette.isDark) palette.borderColor else palette.surfaceBg, dp(18).toFloat())
                    elevation = dp(1).toFloat()
                }
                isClickable = true
                contentDescription = "$label, $count" + if (selected) ", selected" else ""
                setOnClickListener {
                    if (showPrivate != isPrivate) {
                        showPrivate = isPrivate
                        render()
                    }
                }
                addView(ImageView(activity).apply {
                    setImageResource(icon)
                    setColorFilter(ink)
                    layoutParams = LinearLayout.LayoutParams(dp(16), dp(16)).apply { marginEnd = dp(6) }
                })
                addView(Ui.text(activity, if (selected) TextRole.BODY_STRONG else TextRole.BODY, ink, "$label  $count", 1))
            }
        }

        render = {
            segTrack.removeAllViews()
            segTrack.addView(segment("Tabs", tabs.size - privateCount, R.drawable.ic_grid, false))
            segTrack.addView(segment("Private", privateCount, R.drawable.ic_incognito, true))
            reopen?.visibility = if (showPrivate) View.GONE else View.VISIBLE
            newTabLabel.text = if (showPrivate) activity.getString(R.string.new_private_tab) else "New tab"
            newTab.contentDescription = newTabLabel.text
            grid.removeAllViews()
            val shown = tabs.withIndex().filter { it.value.isIncognito == showPrivate }
            // Close all, with a second tap to confirm so one stray tap can't lose every tab.
            f.action.visibility = if (shown.size >= 2) View.VISIBLE else View.GONE
            f.action.text = "Close all"
            f.action.setTextColor(palette.accentColor)
            var armed = false
            val disarm = Runnable {
                armed = false
                f.action.text = "Close all"
                f.action.setTextColor(palette.accentColor)
            }
            f.action.setOnClickListener {
                if (!armed) {
                    armed = true
                    f.action.text = "Close ${shown.size}?"
                    f.action.setTextColor(palette.dangerColor)
                    f.action.postDelayed(disarm, 3000)
                } else {
                    f.action.removeCallbacks(disarm)
                    f.dialog.dismiss()
                    callbacks.onCloseAll(showPrivate)
                }
            }
            if (shown.isEmpty()) {
                grid.addView(Ui.text(activity, TextRole.SUPPORTING, palette.secondaryText,
                    if (showPrivate) "No private tabs open. History, cookies and site data from a private tab are forgotten when you close it."
                    else "No tabs open.").apply {
                    gravity = Gravity.CENTER
                    setPadding(dp(24), dp(28), dp(24), dp(28))
                })
            }
            val dismiss = { f.dialog.dismiss() }
            for (start in shown.indices step 2) {
                val row = LinearLayout(activity).apply {
                    orientation = LinearLayout.HORIZONTAL
                    layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                        .apply { bottomMargin = gap }
                    clipChildren = false
                }
                val a = shown[start]
                row.addView(card(activity, a.value, a.index, a.index == activeIndex, palette, callbacks, dismiss)
                    .also { (it.layoutParams as LinearLayout.LayoutParams).marginEnd = gap / 2 })
                if (start + 1 < shown.size) {
                    val b = shown[start + 1]
                    row.addView(card(activity, b.value, b.index, b.index == activeIndex, palette, callbacks, dismiss)
                        .also { (it.layoutParams as LinearLayout.LayoutParams).marginStart = gap / 2 })
                } else {
                    row.addView(View(activity).apply {
                        layoutParams = LinearLayout.LayoutParams(0, 1, 1f).apply { marginStart = gap / 2 }
                    })
                }
                grid.addView(row)
            }
            // The cards rise in row by row.
            for (i in 0 until grid.childCount) {
                val v = grid.getChildAt(i)
                v.alpha = 0f
                v.translationY = dp(14).toFloat()
                v.animate().alpha(1f).translationY(0f).setStartDelay(40L * i.coerceAtMost(8)).setDuration(280)
                    .setInterpolator(android.view.animation.DecelerateInterpolator(2f)).start()
            }
        }
        render()
        f.dialog.show()
    }

    private fun card(
        activity: Activity,
        tab: BrowserTab,
        index: Int,
        isActive: Boolean,
        palette: BrowserPalette,
        callbacks: Callbacks,
        dismiss: () -> Unit
    ): View {
        // Private tabs always draw with the private palette so they read as private at a glance.
        val p = if (tab.isIncognito) BrowserTheme.resolvePalette("dark", true, isIncognito = true) else palette
        val r = Ui.dp(activity, 22).toFloat()
        val ring = if (isActive) p.accentColor else p.borderColor
        val card = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            background = Ui.rounded(p.surfaceBg, r)
            // The outline sits in the foreground so the thumbnail never covers it.
            foreground = Ui.ripple(p, Ui.rounded(0, r, ring, Ui.dp(activity, if (isActive) 2.5f else 0.8f)), r)
            clipToOutline = true
            // The open tab stands up off the sheet; the others rest close to it.
            elevation = Ui.dp(activity, if (isActive) 8 else 2).toFloat()
            Ui.tintShadow(this, p)
            Ui.pressScale(this, 0.97f)
            isClickable = true
            contentDescription = (if (tab.isIncognito) "Private tab: " else "Tab: ") + titleOf(tab)
            setOnClickListener {
                dismiss()
                callbacks.onSwitchTab(index)
            }
        }

        val head = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(Ui.dp(activity, 12), Ui.dp(activity, 4), Ui.dp(activity, 2), Ui.dp(activity, 4))
        }
        val logo = ImageView(activity).apply {
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 16), Ui.dp(activity, 16)).apply {
                marginEnd = Ui.dp(activity, 8)
            }
        }
        when {
            tab.isOnHome && tab.isIncognito -> logo.apply { setImageResource(R.drawable.ic_incognito); setColorFilter(p.accentColor) }
            tab.isOnHome -> logo.setImageResource(R.drawable.ic_nirvana_emblem)
            else -> SiteIcons.bind(logo, tab.url, null, titleOf(tab), p, fetch = false)
        }
        head.addView(logo)
        head.addView(Ui.text(activity, TextRole.CAPTION, p.primaryText, titleOf(tab), 1).apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        head.addView(ImageView(activity).apply {
            setImageResource(R.drawable.ic_close)
            setColorFilter(p.secondaryText)
            val pad = Ui.dp(activity, 8)
            setPadding(pad, pad, pad, pad)
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 30), Ui.dp(activity, 30)).apply {
                marginEnd = Ui.dp(activity, 4)
            }
            background = Ui.ripple(p, Ui.oval(p.controlBg), Ui.dp(activity, 15).toFloat())
            contentDescription = "Close ${titleOf(tab)}"
            setOnClickListener {
                dismiss()
                callbacks.onCloseTab(index)
            }
        })
        card.addView(head)

        val preview = FrameLayout(activity).apply {
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, Ui.dp(activity, 196))
            setBackgroundColor(p.controlBg)
        }
        val thumb = if (!tab.isOnHome) TabThumbnailStore.get(tab.id) else null
        if (thumb != null) {
            preview.addView(ImageView(activity).apply {
                scaleType = ImageView.ScaleType.CENTER_CROP
                setImageBitmap(thumb)
                layoutParams = FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
            })
        } else {
            val mark = ImageView(activity).apply {
                layoutParams = FrameLayout.LayoutParams(Ui.dp(activity, 36), Ui.dp(activity, 36), Gravity.CENTER)
            }
            when {
                tab.isIncognito -> mark.apply { setImageResource(R.drawable.ic_incognito); setColorFilter(p.accentColor) }
                tab.isOnHome -> mark.setImageResource(R.drawable.ic_nirvana_emblem)
                else -> SiteIcons.bind(mark, tab.url, null, titleOf(tab), p, fetch = false)
            }
            preview.addView(mark)
        }
        card.addView(preview)
        attachSwipeToClose(activity, card) {
            dismiss()
            callbacks.onCloseTab(index)
            callbacks.onSwipedClosed()
        }
        return card
    }

    /**
     * Swipe a card sideways to close its tab: it follows the finger and fades; past a third
     * of its width (or on a quick flick) it flies off and [onClose] runs, otherwise it
     * springs back. Taps and vertical scrolling are left to the card and the sheet.
     */
    @android.annotation.SuppressLint("ClickableViewAccessibility")
    private fun attachSwipeToClose(activity: Activity, card: View, onClose: () -> Unit) {
        val slop = android.view.ViewConfiguration.get(activity).scaledTouchSlop
        var downX = 0f
        var downY = 0f
        var dragging = false
        var tracker: android.view.VelocityTracker? = null
        card.setOnTouchListener { v, e ->
            when (e.actionMasked) {
                android.view.MotionEvent.ACTION_DOWN -> {
                    downX = e.rawX
                    downY = e.rawY
                    dragging = false
                    tracker?.recycle()
                    tracker = android.view.VelocityTracker.obtain().also { it.addMovement(e) }
                    false
                }
                android.view.MotionEvent.ACTION_MOVE -> {
                    tracker?.addMovement(e)
                    val dx = e.rawX - downX
                    val dy = e.rawY - downY
                    if (!dragging && kotlin.math.abs(dx) > slop && kotlin.math.abs(dx) > kotlin.math.abs(dy) * 1.3f) {
                        dragging = true
                        v.parent?.requestDisallowInterceptTouchEvent(true)
                        v.isPressed = false
                        v.cancelLongPress()
                    }
                    if (dragging) {
                        v.translationX = dx
                        v.alpha = (1f - kotlin.math.abs(dx) / (v.width.coerceAtLeast(1) * 1.2f)).coerceIn(0.2f, 1f)
                        v.rotation = dx / v.width.coerceAtLeast(1) * 6f
                    }
                    dragging
                }
                android.view.MotionEvent.ACTION_UP, android.view.MotionEvent.ACTION_CANCEL -> {
                    if (!dragging) {
                        tracker?.recycle()
                        tracker = null
                        return@setOnTouchListener false
                    }
                    dragging = false
                    tracker?.addMovement(e)
                    tracker?.computeCurrentVelocity(1000)
                    val vx = tracker?.xVelocity ?: 0f
                    tracker?.recycle()
                    tracker = null
                    val dx = v.translationX
                    val flick = kotlin.math.abs(vx) > Ui.dp(activity, 900) && kotlin.math.sign(vx) == kotlin.math.sign(dx)
                    val gone = e.actionMasked == android.view.MotionEvent.ACTION_UP &&
                        (kotlin.math.abs(dx) > v.width / 3f || flick)
                    if (gone) {
                        val dir = if (dx >= 0f) 1f else -1f
                        v.animate().translationX(dir * v.width * 1.3f).alpha(0f).rotation(dir * 10f)
                            .setDuration(180).withEndAction { onClose() }.start()
                    } else {
                        v.animate().translationX(0f).alpha(1f).rotation(0f).setDuration(200)
                            .setInterpolator(android.view.animation.OvershootInterpolator(1.2f)).start()
                    }
                    true
                }
                else -> dragging
            }
        }
    }

    private fun titleOf(tab: BrowserTab): String = when {
        tab.isOnHome && tab.isIncognito -> "Private tab"
        tab.isOnHome -> "Start page"
        tab.title.isNotBlank() -> tab.title
        else -> SiteIcons.hostOf(tab.url) ?: "New tab"
    }
}
