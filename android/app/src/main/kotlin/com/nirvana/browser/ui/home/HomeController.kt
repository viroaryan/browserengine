package com.nirvana.browser.ui.home

import android.app.Activity
import android.view.Gravity
import android.view.View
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
        onAddShortcutClick: () -> Unit
    ) {
        container.removeAllViews()
        if (!showShortcuts) {
            container.visibility = View.GONE
            return
        }
        container.visibility = View.VISIBLE

        val cells = mutableListOf<View>()
        for ((index, item) in shortcuts.take(MAX_SHORTCUTS).withIndex()) {
            cells += buildCell(activity, palette, item.title, onClick = { onOpenUrl(item.url) },
                onLongClick = {
                    androidx.appcompat.app.AlertDialog.Builder(activity)
                        .setTitle(item.title)
                        .setMessage(item.url)
                        .setPositiveButton("Open") { _, _ -> onOpenUrl(item.url) }
                        .setNegativeButton("Remove") { _, _ -> onRemoveShortcut(index) }
                        .setNeutralButton("Cancel", null)
                        .show()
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

        val tile = FrameLayout(activity).apply {
            background = Ui.rounded(palette.controlBg, Ui.dp(activity, 18).toFloat())
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 56), Ui.dp(activity, 56))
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

    fun inferShortcutColorHex(url: String, storage: BrowserStorage): String =
        when (storage.inferIconKey(url)) {
            "youtube" -> "#FF0000"
            "reddit" -> "#FF4500"
            "hn" -> "#FF6600"
            else -> "#18223A"
        }
}
