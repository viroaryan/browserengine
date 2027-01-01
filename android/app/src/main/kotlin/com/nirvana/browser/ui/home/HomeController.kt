package com.nirvana.browser.ui.home

import android.app.Activity
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserStorage
import com.nirvana.browser.data.SearchEngine
import com.nirvana.browser.data.ShortcutItem
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole

/**
 * Start page: the four-column shortcut grid and search engine logos.
 */
object HomeController {

    private const val COLUMNS = 4
    private const val MAX_SHORTCUTS = 11

    /** The start page's greeting for an hour of the day (0..23). */
    fun greetingRes(hour: Int): Int = when (hour) {
        in 5..11 -> R.string.greeting_morning
        in 12..16 -> R.string.greeting_afternoon
        in 17..22 -> R.string.greeting_evening
        else -> R.string.greeting_night
    }

    /** Bundled drawable for a shortcut key (kept for callers and tests that need a resource id). */
    fun shortcutDrawableRes(key: String): Int = when (key) {
        "google" -> R.drawable.ic_site_google
        "wiki" -> R.drawable.ic_site_wiki
        "hn" -> R.drawable.ic_site_hn
        "github" -> R.drawable.ic_site_github
        "youtube" -> R.drawable.ic_site_youtube
        "reddit" -> R.drawable.ic_site_reddit
        "ddg" -> R.drawable.ic_site_ddg
        "claude" -> R.drawable.ic_site_claude
        else -> R.drawable.ic_globe
    }

    /** The site a search engine's logo is fetched from. */
    fun engineSiteUrl(engine: SearchEngine): String = when (engine) {
        SearchEngine.GOOGLE -> "https://www.google.com"
        SearchEngine.DUCKDUCKGO -> "https://duckduckgo.com"
        SearchEngine.BING -> "https://www.bing.com"
        SearchEngine.BRAVE -> "https://search.brave.com"
        SearchEngine.ECOSIA -> "https://www.ecosia.org"
    }

    fun engineIconKey(engine: SearchEngine): String? = if (engine == SearchEngine.GOOGLE) "google" else null

    fun bindEngineLogo(view: ImageView, engine: SearchEngine, palette: BrowserPalette) {
        SiteIcons.bind(view, engineSiteUrl(engine), engineIconKey(engine), engine.displayName, palette)
    }

    fun renderShortcutsGrid(
        activity: Activity,
        container: LinearLayout,
        shortcuts: List<ShortcutItem>,
        showShortcuts: Boolean,
        palette: BrowserPalette,
        onOpenUrl: (String) -> Unit,
        onRemoveShortcut: (Int) -> Unit,
        onAddShortcutClick: () -> Unit,
        onOpenInNewTab: ((String) -> Unit)? = null,
        onEditShortcut: ((Int) -> Unit)? = null,
        onMoveShortcut: ((from: Int, to: Int) -> Unit)? = null
    ) {
        container.removeAllViews()
        if (!showShortcuts) {
            container.visibility = View.GONE
            return
        }
        container.visibility = View.VISIBLE

        val cells = mutableListOf<View>()
        val shownCount = shortcuts.take(MAX_SHORTCUTS).size
        for ((index, item) in shortcuts.take(MAX_SHORTCUTS).withIndex()) {
            cells += buildCell(activity, palette, item.title, onClick = { onOpenUrl(item.url) },
                onLongClick = {
                    showShortcutActions(activity, item, palette,
                        onOpen = { onOpenUrl(item.url) },
                        onOpenInNewTab = onOpenInNewTab?.let { f -> { f(item.url) } },
                        onEdit = onEditShortcut?.let { f -> { f(index) } },
                        onMoveEarlier = if (index > 0) onMoveShortcut?.let { f -> { f(index, index - 1) } } else null,
                        onMoveLater = if (index < shownCount - 1) onMoveShortcut?.let { f -> { f(index, index + 1) } } else null,
                        onRemove = { onRemoveShortcut(index) })
                }) { icon -> SiteIcons.bind(icon, item.url, item.iconKey, item.title, palette) }
        }
        cells += buildCell(activity, palette, "Add", muted = true, onClick = onAddShortcutClick) { icon ->
            icon.setImageResource(R.drawable.ic_add)
            icon.setColorFilter(palette.secondaryText)
        }
        while (cells.size % COLUMNS != 0) {
            cells += View(activity).apply { layoutParams = LinearLayout.LayoutParams(0, 1, 1f) }
        }

        for (start in cells.indices step COLUMNS) {
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { bottomMargin = Ui.dp(activity, 8) }
                clipChildren = false
            }
            for (c in 0 until COLUMNS) row.addView(cells[start + c])
            container.addView(row)
        }
    }

    private fun buildCell(
        activity: Activity,
        palette: BrowserPalette,
        title: String,
        muted: Boolean = false,
        onClick: () -> Unit,
        onLongClick: (() -> Unit)? = null,
        bindIcon: (ImageView) -> Unit
    ): View {
        val cell = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            setPadding(Ui.dp(activity, 2), Ui.dp(activity, 6), Ui.dp(activity, 2), Ui.dp(activity, 6))
            background = Ui.ripple(palette, null, Ui.dp(activity, 16).toFloat())
            isClickable = true
            setOnClickListener { onClick() }
            if (onLongClick != null) {
                setOnLongClickListener { onLongClick(); true }
            }
            contentDescription = title
        }
        Ui.pressScale(cell)

        // Raised tiles on the start page's glow: a surface card with a hairline edge and a
        // soft shadow, so the logos read as buttons rather than flat squares.
        val tile = FrameLayout(activity).apply {
            background = if (muted) {
                Ui.rounded(
                    androidx.core.graphics.ColorUtils.setAlphaComponent(palette.surfaceBg, 0x99),
                    Ui.dp(activity, 20).toFloat(),
                    palette.borderColor,
                    Ui.dp(activity, 1)
                )
            } else {
                Ui.rounded(palette.surfaceBg, Ui.dp(activity, 20).toFloat(), palette.borderColor, maxOf(1, Ui.dp(activity, 0.7f)))
            }
            elevation = if (muted) 0f else Ui.dp(activity, 3).toFloat()
            Ui.tintShadow(this, palette)
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 58), Ui.dp(activity, 58))
        }
        val icon = ImageView(activity).apply {
            scaleType = ImageView.ScaleType.FIT_CENTER
            layoutParams = FrameLayout.LayoutParams(
                Ui.dp(activity, if (muted) 24 else 30),
                Ui.dp(activity, if (muted) 24 else 30),
                Gravity.CENTER
            )
        }
        bindIcon(icon)
        tile.addView(icon)

        val label: TextView = Ui.text(
            activity,
            TextRole.CAPTION,
            if (muted) palette.secondaryText else palette.primaryText,
            title,
            maxLines = 1
        ).apply {
            gravity = Gravity.CENTER
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = Ui.dp(activity, 8) }
        }

        cell.addView(tile)
        cell.addView(label)
        return cell
    }

    /** A long-pressed shortcut's sheet: its tile and address, then open, new tab, edit, move, remove. */
    private fun showShortcutActions(
        activity: Activity,
        item: ShortcutItem,
        palette: BrowserPalette,
        onOpen: () -> Unit,
        onOpenInNewTab: (() -> Unit)?,
        onEdit: (() -> Unit)?,
        onMoveEarlier: (() -> Unit)?,
        onMoveLater: (() -> Unit)?,
        onRemove: () -> Unit
    ) {
        val p = palette
        fun dp(v: Int) = Ui.dp(activity, v)
        val f = com.nirvana.browser.ui.sheets.BrowserListsSheet.frame(activity, p, item.title)
        val head = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(20), 0, dp(20), dp(10))
        }
        val tile = FrameLayout(activity).apply {
            background = Ui.rounded(p.controlBg, dp(12).toFloat())
            layoutParams = LinearLayout.LayoutParams(dp(40), dp(40)).apply { marginEnd = dp(14) }
        }
        val logo = ImageView(activity).apply { layoutParams = FrameLayout.LayoutParams(dp(24), dp(24), Gravity.CENTER) }
        SiteIcons.bind(logo, item.url, item.iconKey, item.title, p, fetch = false)
        tile.addView(logo)
        head.addView(tile)
        head.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, item.url, 2).apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        f.body.addView(head)
        f.body.addView(Ui.insetDivider(activity, p, 0))
        fun action(icon: Int, title: String, well: Int, color: Int = p.primaryText, run: () -> Unit) {
            val row = Ui.row(activity, p, icon, title, titleColor = color, iconWell = well) {
                f.dialog.dismiss()
                run()
            }
            row.setPadding(dp(20), row.paddingTop, dp(20), row.paddingBottom)
            f.body.addView(row)
        }
        action(R.drawable.ic_open_external, "Open", Ui.Wells.INDIGO, run = onOpen)
        if (onOpenInNewTab != null) action(R.drawable.ic_add, "Open in new tab", Ui.Wells.VIOLET, run = onOpenInNewTab)
        if (onEdit != null) action(R.drawable.ic_pin, "Edit shortcut", Ui.Wells.BLUE, run = onEdit)
        if (onMoveEarlier != null) action(R.drawable.ic_back, "Move earlier", Ui.Wells.TEAL, run = onMoveEarlier)
        if (onMoveLater != null) action(R.drawable.ic_forward, "Move later", Ui.Wells.TEAL, run = onMoveLater)
        action(R.drawable.ic_trash, "Remove from start page", Ui.Wells.RED, p.dangerColor, onRemove)
        f.dialog.show()
    }

    /** [list] with the item at [from] moved to [to]; out-of-range moves leave it as it is. */
    fun <T> moved(list: List<T>, from: Int, to: Int): List<T> {
        if (from !in list.indices || to !in list.indices || from == to) return list
        val m = list.toMutableList()
        m.add(to, m.removeAt(from))
        return m
    }

    /** Search result pages aren't worth jumping back to; real pages are. */
    fun isSearchResultsUrl(url: String): Boolean {
        val u = url.lowercase()
        return ("?q=" in u || "&q=" in u) &&
            listOf("google.", "duckduckgo.com", "bing.com", "search.brave.com", "ecosia.org").any { it in u }
    }

    /** Up to [max] recently visited pages, newest first, one per address, no search results. */
    fun recentPages(history: List<com.nirvana.browser.data.HistoryItem>, max: Int = 6): List<com.nirvana.browser.data.HistoryItem> {
        val seen = HashSet<String>()
        return history.asSequence()
            .filter { it.url.startsWith("http") && !isSearchResultsUrl(it.url) }
            .filter { seen.add(it.url.substringBefore('#')) }
            .take(max)
            .toList()
    }

    /**
     * "Jump back in": a sideways row of cards for recently visited pages, each with the
     * site's logo, the page title and the site. Hidden when there is nothing to show.
     */
    fun renderRecent(
        activity: Activity,
        section: LinearLayout,
        pages: List<com.nirvana.browser.data.HistoryItem>,
        palette: BrowserPalette,
        onOpenUrl: (String) -> Unit
    ) {
        section.removeAllViews()
        if (pages.isEmpty()) {
            section.visibility = View.GONE
            return
        }
        section.visibility = View.VISIBLE
        fun dp(v: Int) = Ui.dp(activity, v)
        section.addView(Ui.text(activity, TextRole.LABEL, palette.secondaryText, "Jump back in").apply {
            setPadding(dp(4), 0, 0, dp(10))
        })
        val row = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(0, 0, dp(8), dp(8))
            clipToPadding = false
            clipChildren = false
        }
        for (item in pages) {
            val host = SiteIcons.hostOf(item.url) ?: item.url
            val card = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                val r = dp(18).toFloat()
                background = Ui.ripple(palette, Ui.rounded(palette.surfaceBg, r, palette.borderColor, maxOf(1, Ui.dp(activity, 0.7f))), r)
                elevation = dp(2).toFloat()
                Ui.tintShadow(this, palette)
                setPadding(dp(14), dp(14), dp(14), dp(14))
                layoutParams = LinearLayout.LayoutParams(dp(168), ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                    marginEnd = dp(10)
                }
                isClickable = true
                contentDescription = "${item.title}, $host"
                setOnClickListener { onOpenUrl(item.url) }
            }
            Ui.pressScale(card)
            val logo = ImageView(activity).apply {
                layoutParams = LinearLayout.LayoutParams(dp(24), dp(24))
            }
            SiteIcons.bind(logo, item.url, null, item.title, palette, fetch = false)
            card.addView(logo)
            card.addView(Ui.text(activity, TextRole.BODY_STRONG, palette.primaryText, item.title.ifBlank { host }, 2).apply {
                setPadding(0, dp(10), 0, dp(2))
                minLines = 2
            })
            card.addView(Ui.text(activity, TextRole.CAPTION, palette.secondaryText, host, 1))
            row.addView(card)
        }
        section.addView(android.widget.HorizontalScrollView(activity).apply {
            isHorizontalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_NEVER
            clipToPadding = false
            clipChildren = false
            addView(row)
        })
    }

    fun inferShortcutColorHex(url: String, storage: BrowserStorage): String =
        when (storage.inferIconKey(url)) {
            "youtube" -> "#FF0000"
            "reddit" -> "#FF4500"
            "hn" -> "#FF6600"
            else -> "#18223A"
        }
}
