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
    }

    fun show(
        activity: Activity,
        tabs: List<BrowserTab>,
        activeIndex: Int,
        palette: BrowserPalette,
        callbacks: Callbacks
    ) {
        val title = if (tabs.size == 1) "1 tab" else "${tabs.size} tabs"
        val f = BrowserListsSheet.frame(activity, palette, title, fullHeight = tabs.size > 2)
        f.action.visibility = View.VISIBLE
        f.action.text = activity.getString(R.string.new_private_tab)
        f.action.setOnClickListener {
            f.dialog.dismiss()
            callbacks.onNewTab(true)
        }

        val gap = Ui.dp(activity, 12)
        val grid = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(Ui.dp(activity, 16), Ui.dp(activity, 6), Ui.dp(activity, 16), 0)
            // Cards cast shadows past their rows.
            clipChildren = false
            clipToPadding = false
        }
        for (start in tabs.indices step 2) {
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                    .apply { bottomMargin = gap }
                clipChildren = false
            }
            val dismiss = { f.dialog.dismiss() }
            row.addView(card(activity, tabs[start], start, start == activeIndex, palette, callbacks, dismiss)
                .also { (it.layoutParams as LinearLayout.LayoutParams).marginEnd = gap / 2 })
            if (start + 1 < tabs.size) {
                row.addView(card(activity, tabs[start + 1], start + 1, start + 1 == activeIndex, palette, callbacks, dismiss)
                    .also { (it.layoutParams as LinearLayout.LayoutParams).marginStart = gap / 2 })
            } else {
                row.addView(View(activity).apply {
                    layoutParams = LinearLayout.LayoutParams(0, 1, 1f).apply { marginStart = gap / 2 }
                })
            }
            grid.addView(row)
        }
        f.body.addView(grid)

        // New tab: a gradient pill with a plus, the one primary action of the sheet.
        val radius = Ui.dp(activity, 26).toFloat()
        val newTab = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            background = Ui.ripple(palette, Ui.accentGradient(palette, radius), radius)
            elevation = Ui.dp(activity, 4).toFloat()
            Ui.tintShadow(this, palette)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, Ui.dp(activity, 52)).apply {
                setMargins(Ui.dp(activity, 16), Ui.dp(activity, 8), Ui.dp(activity, 16), Ui.dp(activity, 6))
            }
            isClickable = true
            contentDescription = "New tab"
            setOnClickListener {
                f.dialog.dismiss()
                callbacks.onNewTab(false)
            }
            addView(ImageView(activity).apply {
                setImageResource(R.drawable.ic_add)
                setColorFilter(palette.onAccent)
                layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 20), Ui.dp(activity, 20)).apply {
                    marginEnd = Ui.dp(activity, 8)
                }
            })
            addView(Ui.text(activity, TextRole.BODY_STRONG, palette.onAccent, "New tab"))
        }
        f.body.addView(newTab)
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
        return card
    }

    private fun titleOf(tab: BrowserTab): String = when {
        tab.isOnHome && tab.isIncognito -> "Private tab"
        tab.isOnHome -> "Start page"
        tab.title.isNotBlank() -> tab.title
        else -> SiteIcons.hostOf(tab.url) ?: "New tab"
    }
}
