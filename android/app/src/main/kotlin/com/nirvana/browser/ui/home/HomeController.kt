package com.nirvana.browser.ui.home

import android.app.Activity
import android.graphics.Color
import android.graphics.Typeface
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.content.ContextCompat
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserStorage
import com.nirvana.browser.data.SearchEngine
import com.nirvana.browser.data.ShortcutItem
import com.nirvana.browser.ui.chrome.DrawableFactory
import com.nirvana.browser.ui.theme.BrowserPalette

/**
 * Manages the Start Page search engine pills and 4-column Speed Dial shortcut grid.
 */
object HomeController {

    fun updateSearchPills(
        activity: Activity,
        selected: SearchEngine,
        palette: BrowserPalette,
        pills: List<Pair<TextView, SearchEngine>>
    ) {
        for ((pill, engine) in pills) {
            val isSel = engine == selected
            pill.background = if (isSel) {
                DrawableFactory.filledBox(activity, palette.accentColor, 18f)
            } else {
                DrawableFactory.strokeBox(activity, palette.controlBg, palette.borderColor, 18f)
            }
            pill.setTextColor(if (isSel) Color.WHITE else palette.primaryText)
            pill.typeface = if (isSel) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
        }
    }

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

        val tileCells = mutableListOf<View>()
        val items = shortcuts.take(7)
        for ((index, item) in items.withIndex()) {
            tileCells.add(
                buildShortcutCell(
                    activity = activity,
                    item = item,
                    palette = palette,
                    onOpen = { onOpenUrl(item.url) },
                    onRemove = {
                        androidx.appcompat.app.AlertDialog.Builder(activity)
                            .setTitle(item.title)
                            .setMessage(item.url)
                            .setPositiveButton("Open") { _, _ -> onOpenUrl(item.url) }
                            .setNegativeButton("Remove") { _, _ -> onRemoveShortcut(index) }
                            .setNeutralButton("Cancel", null)
                            .show()
                    }
                )
            )
        }
        tileCells.add(buildAddCell(activity, palette, onAddShortcutClick))

        // Pad to multiple of 4 so grid columns align cleanly
        while (tileCells.size % 4 != 0) {
            tileCells.add(View(activity).apply {
                layoutParams = LinearLayout.LayoutParams(0, 1, 1f)
            })
        }

        val rowGap = DrawableFactory.dp(activity, 12)
        var i = 0
        while (i < tileCells.size) {
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { bottomMargin = rowGap }
            }
            for (c in 0 until 4) {
                row.addView(tileCells[i + c])
            }
            container.addView(row)
            i += 4
        }
    }

    private fun buildShortcutCell(
        activity: Activity,
        item: ShortcutItem,
        palette: BrowserPalette,
        onOpen: () -> Unit,
        onRemove: () -> Unit
    ): View {
        val cell = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            setPadding(
                DrawableFactory.dp(activity, 4),
                DrawableFactory.dp(activity, 4),
                DrawableFactory.dp(activity, 4),
                DrawableFactory.dp(activity, 4)
            )
            setOnClickListener { onOpen() }
            setOnLongClickListener {
                onRemove()
                true
            }
        }

        val tileBox = LinearLayout(activity).apply {
            gravity = Gravity.CENTER
            background = DrawableFactory.strokeBox(
                activity,
                palette.surfaceBg,
                palette.borderColor,
                cornerDp = 16f
            )
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 52),
                DrawableFactory.dp(activity, 52)
            )
        }

        val icon = ImageView(activity).apply {
            val resId = shortcutDrawableRes(item.iconKey)
            setImageDrawable(ContextCompat.getDrawable(activity, resId))
            if (palette.isDark && (item.iconKey == "google" || item.iconKey == "wiki" || item.iconKey == "github" || item.iconKey == "globe")) {
                setColorFilter(palette.primaryText)
            } else if (item.iconKey == "globe") {
                setColorFilter(palette.accentColor)
            }
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 24),
                DrawableFactory.dp(activity, 24)
            )
        }
        tileBox.addView(icon)

        val tvTitle = TextView(activity).apply {
            text = item.title
            textSize = 11.5f
            gravity = Gravity.CENTER
            setTextColor(palette.primaryText)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = DrawableFactory.dp(activity, 6) }
        }

        cell.addView(tileBox)
        cell.addView(tvTitle)
        return cell
    }

    private fun buildAddCell(
        activity: Activity,
        palette: BrowserPalette,
        onClick: () -> Unit
    ): View {
        val cell = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            setPadding(
                DrawableFactory.dp(activity, 4),
                DrawableFactory.dp(activity, 4),
                DrawableFactory.dp(activity, 4),
                DrawableFactory.dp(activity, 4)
            )
            setOnClickListener { onClick() }
        }

        val tileBox = LinearLayout(activity).apply {
            gravity = Gravity.CENTER
            background = DrawableFactory.strokeBox(
                activity,
                palette.controlBg,
                palette.borderColor,
                cornerDp = 16f
            )
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 52),
                DrawableFactory.dp(activity, 52)
            )
        }
        tileBox.addView(ImageView(activity).apply {
            setImageResource(R.drawable.ic_add)
            setColorFilter(palette.secondaryText)
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 22),
                DrawableFactory.dp(activity, 22)
            )
        })

        val label = TextView(activity).apply {
            text = "Add Site"
            textSize = 11.5f
            gravity = Gravity.CENTER
            setTextColor(palette.secondaryText)
            maxLines = 1
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = DrawableFactory.dp(activity, 6) }
        }

        cell.addView(tileBox)
        cell.addView(label)
        return cell
    }

    fun inferShortcutColorHex(url: String, storage: BrowserStorage): String =
        when (storage.inferIconKey(url)) {
            "hn", "ddg", "reddit" -> "#2563EB"
            "youtube" -> "#DC2626"
            else -> "#1E293B"
        }
}
