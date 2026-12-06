package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.content.ContextCompat
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BookmarkItem
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.data.HistoryItem
import com.nirvana.browser.data.SearchEngine
import com.nirvana.browser.ui.chrome.DrawableFactory
import com.nirvana.browser.ui.theme.BrowserPalette

/**
 * Modular bottom sheets for Bookmarks, Browsing History, and Search Engine selection.
 */
object BrowserListsSheet {

    fun showBookmarks(
        activity: Activity,
        bookmarks: MutableList<BookmarkItem>,
        currentTab: BrowserTab,
        palette: BrowserPalette,
        onOpenUrl: (String) -> Unit,
        onAddBookmark: () -> Unit,
        onDeleteBookmark: (BookmarkItem) -> Unit
    ) {
        val dialog = BottomSheetDialog(activity)
        val view = activity.layoutInflater.inflate(R.layout.sheet_list, null)
        prepareSheetSurface(dialog, view, palette)

        view.findViewById<ImageView>(R.id.ivSheetHeaderIcon).apply {
            setImageResource(R.drawable.ic_bookmarks)
            setColorFilter(palette.primaryText)
        }
        view.findViewById<TextView>(R.id.tvSheetTitle).apply {
            text = "Bookmarks"
            setTextColor(palette.primaryText)
        }

        val btnAdd = view.findViewById<TextView>(R.id.btnSheetActionPrimary)
        val container = view.findViewById<LinearLayout>(R.id.sheetListContainer)

        fun renderList() {
            container.removeAllViews()
            val canBookmark = !currentTab.isOnHome &&
                currentTab.url.isNotEmpty() &&
                bookmarks.none { it.url == currentTab.url }
            if (canBookmark) {
                btnAdd.visibility = View.VISIBLE
                btnAdd.text = "+ This Page"
                btnAdd.setTextColor(Color.WHITE)
                btnAdd.background = DrawableFactory.filledBox(activity, palette.accentColor, 16f)
                btnAdd.setOnClickListener {
                    onAddBookmark()
                    dialog.dismiss()
                }
            } else {
                btnAdd.visibility = View.GONE
            }

            if (bookmarks.isEmpty()) {
                container.addView(emptyMessage(activity, "No saved bookmarks yet", palette))
                return
            }

            for (item in bookmarks.toList()) {
                container.addView(
                    buildLinkRow(
                        activity = activity,
                        title = item.title,
                        url = item.url,
                        palette = palette,
                        onOpen = {
                            dialog.dismiss()
                            onOpenUrl(item.url)
                        },
                        onDelete = {
                            onDeleteBookmark(item)
                            bookmarks.removeAll { it.url == item.url }
                            renderList()
                        }
                    )
                )
            }
        }

        renderList()
        dialog.setContentView(view)
        dialog.show()
    }

    fun showHistory(
        activity: Activity,
        history: MutableList<HistoryItem>,
        palette: BrowserPalette,
        onOpenUrl: (String) -> Unit,
        onClearAll: () -> Unit,
        onDeleteItem: (HistoryItem) -> Unit
    ) {
        val dialog = BottomSheetDialog(activity)
        val view = activity.layoutInflater.inflate(R.layout.sheet_list, null)
        prepareSheetSurface(dialog, view, palette)

        view.findViewById<ImageView>(R.id.ivSheetHeaderIcon).apply {
            setImageResource(R.drawable.ic_history)
            setColorFilter(palette.primaryText)
        }
        view.findViewById<TextView>(R.id.tvSheetTitle).apply {
            text = "History"
            setTextColor(palette.primaryText)
        }

        val btnClear = view.findViewById<TextView>(R.id.btnSheetActionPrimary)
        val container = view.findViewById<LinearLayout>(R.id.sheetListContainer)

        fun renderList() {
            container.removeAllViews()
            if (history.isNotEmpty()) {
                btnClear.visibility = View.VISIBLE
                btnClear.text = "Clear"
                btnClear.setTextColor(Color.WHITE)
                btnClear.background = DrawableFactory.filledBox(activity, palette.dangerColor, 16f)
                btnClear.setOnClickListener {
                    onClearAll()
                    history.clear()
                    renderList()
                }
            } else {
                btnClear.visibility = View.GONE
            }

            if (history.isEmpty()) {
                container.addView(emptyMessage(activity, "Browsing history is empty", palette))
                return
            }

            for (item in history.toList()) {
                container.addView(
                    buildLinkRow(
                        activity = activity,
                        title = item.title,
                        url = item.url,
                        palette = palette,
                        onOpen = {
                            dialog.dismiss()
                            onOpenUrl(item.url)
                        },
                        onDelete = {
                            onDeleteItem(item)
                            history.remove(item)
                            renderList()
                        }
                    )
                )
            }
        }

        renderList()
        dialog.setContentView(view)
        dialog.show()
    }

    fun showSearchEngines(
        activity: Activity,
        selected: SearchEngine,
        palette: BrowserPalette,
        onSelect: (SearchEngine) -> Unit
    ) {
        val dialog = BottomSheetDialog(activity)
        val view = activity.layoutInflater.inflate(R.layout.sheet_list, null)
        prepareSheetSurface(dialog, view, palette)

        view.findViewById<ImageView>(R.id.ivSheetHeaderIcon).apply {
            setImageResource(R.drawable.ic_search)
            setColorFilter(palette.primaryText)
        }
        view.findViewById<TextView>(R.id.tvSheetTitle).apply {
            text = "Search Engine"
            setTextColor(palette.primaryText)
        }

        val container = view.findViewById<LinearLayout>(R.id.sheetListContainer)
        for (engine in SearchEngine.entries) {
            val isSelected = engine == selected
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(
                    DrawableFactory.dp(activity, 18),
                    DrawableFactory.dp(activity, 14),
                    DrawableFactory.dp(activity, 18),
                    DrawableFactory.dp(activity, 14)
                )
                if (isSelected) {
                    setBackgroundColor(palette.activeRowBg)
                } else {
                    val tv = android.util.TypedValue()
                    if (activity.theme.resolveAttribute(
                            android.R.attr.selectableItemBackground,
                            tv,
                            true
                        )
                    ) {
                        setBackgroundResource(tv.resourceId)
                    }
                }
                setOnClickListener {
                    dialog.dismiss()
                    onSelect(engine)
                }
            }

            val badge = TextView(activity).apply {
                text = engine.shortCode
                textSize = 12f
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
                setTextColor(Color.WHITE)
                background = DrawableFactory.circleBadge(
                    if (isSelected) palette.accentColor else palette.secondaryText
                )
                layoutParams = LinearLayout.LayoutParams(
                    DrawableFactory.dp(activity, 34),
                    DrawableFactory.dp(activity, 34)
                )
            }

            val col = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                layoutParams = LinearLayout.LayoutParams(
                    0,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    1f
                ).apply { marginStart = DrawableFactory.dp(activity, 14) }
            }
            col.addView(TextView(activity).apply {
                text = engine.displayName
                textSize = 15f
                typeface = Typeface.DEFAULT_BOLD
                setTextColor(palette.primaryText)
            })
            val subtitleHost = try {
                Uri.parse(engine.homeUrl).host?.removePrefix("www.") ?: engine.homeUrl
            } catch (_: Exception) {
                engine.homeUrl
            }
            col.addView(TextView(activity).apply {
                text = subtitleHost
                textSize = 12f
                setTextColor(palette.secondaryText)
            })

            row.addView(badge)
            row.addView(col)

            if (isSelected) {
                row.addView(ImageView(activity).apply {
                    setImageResource(R.drawable.ic_check)
                    setColorFilter(palette.accentColor)
                    layoutParams = LinearLayout.LayoutParams(
                        DrawableFactory.dp(activity, 20),
                        DrawableFactory.dp(activity, 20)
                    )
                })
            }

            container.addView(row)
        }

        dialog.setContentView(view)
        dialog.show()
    }

    private fun prepareSheetSurface(
        dialog: BottomSheetDialog,
        view: View,
        palette: BrowserPalette
    ) {
        view.findViewById<View>(R.id.listSheetRoot)?.background =
            DrawableFactory.topRoundedBox(view.context, palette.surfaceBg, 22f)
        dialog.setOnShowListener {
            dialog.findViewById<View>(com.google.android.material.R.id.design_bottom_sheet)
                ?.setBackgroundColor(Color.TRANSPARENT)
        }
    }

    private fun emptyMessage(activity: Activity, msg: String, palette: BrowserPalette): View =
        TextView(activity).apply {
            text = msg
            textSize = 14f
            gravity = Gravity.CENTER
            setTextColor(palette.secondaryText)
            setPadding(0, DrawableFactory.dp(activity, 32), 0, DrawableFactory.dp(activity, 32))
        }

    private fun buildLinkRow(
        activity: Activity,
        title: String,
        url: String,
        palette: BrowserPalette,
        onOpen: () -> Unit,
        onDelete: () -> Unit
    ): View {
        val host = try {
            Uri.parse(url).host?.removePrefix("www.") ?: url
        } catch (_: Exception) {
            url
        }
        val initial = host.firstOrNull { it.isLetterOrDigit() }?.uppercaseChar()?.toString() ?: "W"

        val row = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(
                DrawableFactory.dp(activity, 18),
                DrawableFactory.dp(activity, 11),
                DrawableFactory.dp(activity, 10),
                DrawableFactory.dp(activity, 11)
            )
            val tv = android.util.TypedValue()
            if (activity.theme.resolveAttribute(
                    android.R.attr.selectableItemBackground,
                    tv,
                    true
                )
            ) {
                setBackgroundResource(tv.resourceId)
            }
            setOnClickListener { onOpen() }
        }

        val badge = TextView(activity).apply {
            text = initial
            textSize = 13f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            setTextColor(Color.WHITE)
            background = DrawableFactory.circleBadge(palette.accentColor)
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 34),
                DrawableFactory.dp(activity, 34)
            )
        }

        val col = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(
                0,
                LinearLayout.LayoutParams.WRAP_CONTENT,
                1f
            ).apply {
                marginStart = DrawableFactory.dp(activity, 13)
                marginEnd = DrawableFactory.dp(activity, 8)
            }
        }
        col.addView(TextView(activity).apply {
            text = title.ifBlank { host }
            textSize = 14.5f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(palette.primaryText)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        })
        col.addView(TextView(activity).apply {
            text = url
            textSize = 11.5f
            setTextColor(palette.secondaryText)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        })

        val btnDelete = ImageView(activity).apply {
            setImageDrawable(ContextCompat.getDrawable(activity, R.drawable.ic_close))
            setColorFilter(palette.secondaryText)
            setPadding(
                DrawableFactory.dp(activity, 8),
                DrawableFactory.dp(activity, 8),
                DrawableFactory.dp(activity, 8),
                DrawableFactory.dp(activity, 8)
            )
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 34),
                DrawableFactory.dp(activity, 34)
            )
            setOnClickListener { onDelete() }
        }

        row.addView(badge)
        row.addView(col)
        row.addView(btnDelete)
        return row
    }
}
