package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.graphics.Color
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import com.google.android.material.bottomsheet.BottomSheetBehavior
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BookmarkItem
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.data.HistoryItem
import com.nirvana.browser.data.SearchEngine
import com.nirvana.browser.ui.home.HomeController
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole
import java.text.DateFormat
import java.util.Calendar
import java.util.Date

/** Bottom sheets for bookmarks, history and the search engine choice. */
object BrowserListsSheet {

    /** Shared sheet frame: handle, title row with an optional text action, scrolling body. */
    class Frame(val dialog: BottomSheetDialog, val body: LinearLayout, val action: TextView)

    fun frame(activity: Activity, p: BrowserPalette, title: String, fullHeight: Boolean = false): Frame {
        val dialog = BottomSheetDialog(activity)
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
                bottomMargin = Ui.dp(activity, 8)
            }
        })
        val head = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = Ui.dp(activity, 52)
            setPadding(Ui.dp(activity, 20), 0, Ui.dp(activity, 8), 0)
        }
        head.addView(Ui.text(activity, TextRole.HEADLINE, p.primaryText, title).apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        val action = Ui.text(activity, TextRole.LABEL, p.accentColor, "").apply {
            setPadding(Ui.dp(activity, 14), Ui.dp(activity, 10), Ui.dp(activity, 14), Ui.dp(activity, 10))
            background = Ui.ripple(p, null, Ui.dp(activity, 18).toFloat())
            visibility = View.GONE
        }
        head.addView(action)
        root.addView(head)

        val body = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, Ui.dp(activity, 2), 0, Ui.dp(activity, 4))
        }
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
                if (fullHeight) behavior.state = BottomSheetBehavior.STATE_EXPANDED
            }
        }
        dialog.window?.let { Ui.setSystemBarColors(it, status = null, navigation = p.surfaceBg) }
        return Frame(dialog, body, action)
    }

    fun showBookmarks(
        activity: Activity,
        bookmarks: MutableList<BookmarkItem>,
        currentTab: BrowserTab,
        palette: BrowserPalette,
        onOpenUrl: (String) -> Unit,
        onAddBookmark: () -> Unit,
        onDeleteBookmark: (BookmarkItem) -> Unit,
        onLongPress: ((url: String, title: String) -> Unit)? = null
    ) {
        val f = frame(activity, palette, "Bookmarks", fullHeight = bookmarks.size > 6)
        var query = ""
        val list = LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL }
        lateinit var render: () -> Unit
        if (bookmarks.size > 5) {
            f.body.addView(searchBox(activity, palette, "Search bookmarks") { q ->
                query = q
                render()
            })
        }
        f.body.addView(list)

        render = render@{
            list.removeAllViews()
            val canBookmark = !currentTab.isOnHome && currentTab.url.isNotEmpty() &&
                bookmarks.none { it.url == currentTab.url }
            f.action.visibility = if (canBookmark) View.VISIBLE else View.GONE
            f.action.text = activity.getString(R.string.bookmark_this_page)
            f.action.setOnClickListener {
                onAddBookmark()
                f.dialog.dismiss()
            }
            if (bookmarks.isEmpty()) {
                list.addView(empty(activity, palette, R.drawable.ic_bookmarks,
                    "No bookmarks yet", "Tap the star on any page to keep it here."))
                return@render
            }
            val shown = bookmarks.toList().filter { matchesWords(it.title, it.url, query) }
            if (shown.isEmpty()) {
                list.addView(empty(activity, palette, R.drawable.ic_search,
                    "Nothing found", "No bookmark matches \"$query\"."))
                return@render
            }
            for (item in shown) {
                list.addView(linkRow(activity, palette, item.title, item.url, null, fetchIcon = true,
                    onOpen = {
                        f.dialog.dismiss()
                        onOpenUrl(item.url)
                    },
                    onDelete = {
                        onDeleteBookmark(item)
                        bookmarks.removeAll { it.url == item.url }
                        render()
                    }).withLongPress(f, item.url, item.title, onLongPress))
            }
        }
        render()
        f.dialog.show()
    }

    fun showHistory(
        activity: Activity,
        history: MutableList<HistoryItem>,
        palette: BrowserPalette,
        onOpenUrl: (String) -> Unit,
        onClearAll: () -> Unit,
        onDeleteItem: (HistoryItem) -> Unit,
        onLongPress: ((url: String, title: String) -> Unit)? = null
    ) {
        val f = frame(activity, palette, "History", fullHeight = history.size > 6)
        var query = ""

        // A search box over the list (for longer histories): matches titles and addresses.
        val list = LinearLayout(activity).apply { orientation = LinearLayout.VERTICAL }
        lateinit var render: () -> Unit
        if (history.size > 5) {
            f.body.addView(searchBox(activity, palette, "Search history") { q ->
                query = q
                render()
            })
        }
        f.body.addView(list)

        render = render@{
            list.removeAllViews()
            f.action.visibility = if (history.isEmpty()) View.GONE else View.VISIBLE
            f.action.text = activity.getString(R.string.clear_all)
            f.action.setTextColor(palette.dangerColor)
            f.action.setOnClickListener {
                onClearAll()
                history.clear()
                render()
            }
            if (history.isEmpty()) {
                list.addView(empty(activity, palette, R.drawable.ic_history,
                    "No history", "Pages you visit in normal tabs show up here."))
                return@render
            }
            val shown = history.toList().filter { matchesHistory(it, query) }
            if (shown.isEmpty()) {
                list.addView(empty(activity, palette, R.drawable.ic_search,
                    "Nothing found", "No page in your history matches \"$query\"."))
                return@render
            }
            var lastDay = ""
            for (item in shown) {
                val day = dayLabel(item.visitedAt)
                if (day != lastDay) {
                    list.addView(Ui.text(activity, TextRole.LABEL, palette.secondaryText, day).apply {
                        setPadding(Ui.dp(activity, 20), Ui.dp(activity, 12), 0, Ui.dp(activity, 4))
                    })
                    lastDay = day
                }
                list.addView(linkRow(activity, palette, item.title, item.url, timeLabel(item.visitedAt),
                    fetchIcon = false,
                    onOpen = {
                        f.dialog.dismiss()
                        onOpenUrl(item.url)
                    },
                    onDelete = {
                        onDeleteItem(item)
                        history.remove(item)
                        render()
                    }).withLongPress(f, item.url, item.title, onLongPress))
            }
        }
        render()
        f.dialog.show()
    }

    /** Whether a history entry matches a search: every word in its title or address. */
    fun matchesHistory(item: HistoryItem, query: String): Boolean = matchesWords(item.title, item.url, query)

    /** Every word of [query] appears in [title] or [url] (case ignored). */
    fun matchesWords(title: String, url: String, query: String): Boolean {
        if (query.isBlank()) return true
        val hay = ("$title $url").lowercase()
        return query.lowercase().split(Regex("\\s+")).filter { it.isNotEmpty() }.all { it in hay }
    }

    /** A rounded search field for a sheet's list; [onQuery] gets the trimmed text as it changes. */
    private fun searchBox(activity: Activity, palette: BrowserPalette, hintText: String, onQuery: (String) -> Unit): View {
        val box = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = Ui.rounded(palette.controlBg, Ui.dp(activity, 22).toFloat())
            setPadding(Ui.dp(activity, 14), 0, Ui.dp(activity, 10), 0)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, Ui.dp(activity, 44)).apply {
                setMargins(Ui.dp(activity, 16), 0, Ui.dp(activity, 16), Ui.dp(activity, 6))
            }
        }
        box.addView(Ui.icon(activity, R.drawable.ic_search, 18, palette.secondaryText))
        box.addView(android.widget.EditText(activity).apply {
            hint = hintText
            background = null
            setSingleLine()
            setTextColor(palette.primaryText)
            setHintTextColor(palette.secondaryText)
            com.nirvana.browser.ui.theme.Type.apply(this, TextRole.BODY)
            setPadding(Ui.dp(activity, 10), 0, 0, 0)
            // Autofill exists from Android 8; older versions have nothing to turn off.
            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.O) {
                importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
            }
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f)
            addTextChangedListener(object : android.text.TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
                override fun onTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
                override fun afterTextChanged(s: android.text.Editable?) = onQuery(s?.toString()?.trim().orEmpty())
            })
        })
        return box
    }

    fun showSearchEngines(
        activity: Activity,
        selected: SearchEngine,
        palette: BrowserPalette,
        onSelect: (SearchEngine) -> Unit
    ) {
        val f = frame(activity, palette, "Search engine")
        for (engine in SearchEngine.entries) {
            val isSelected = engine == selected
            val check = Ui.icon(activity, R.drawable.ic_check, 20, palette.accentColor).apply {
                visibility = if (isSelected) View.VISIBLE else View.INVISIBLE
            }
            val host = SiteIcons.hostOf(HomeController.engineSiteUrl(engine)) ?: ""
            val row = Ui.row(activity, palette, null, engine.displayName, host, check) {
                f.dialog.dismiss()
                onSelect(engine)
            }
            row.setPadding(Ui.dp(activity, 16), row.paddingTop, Ui.dp(activity, 16), row.paddingBottom)
            // The chosen engine's row is tinted with the accent; each logo sits on a tile.
            if (isSelected) {
                val r = Ui.dp(activity, 18).toFloat()
                row.background = Ui.ripple(palette, Ui.rounded(palette.accentSoftBg, r), r)
                row.layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                    setMargins(Ui.dp(activity, 8), 0, Ui.dp(activity, 8), 0)
                }
            }
            val tile = android.widget.FrameLayout(activity).apply {
                background = Ui.rounded(if (isSelected) palette.surfaceBg else palette.controlBg, Ui.dp(activity, 12).toFloat())
                layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 42), Ui.dp(activity, 42)).apply {
                    marginEnd = Ui.dp(activity, 14)
                }
            }
            val logo = ImageView(activity).apply {
                layoutParams = android.widget.FrameLayout.LayoutParams(Ui.dp(activity, 24), Ui.dp(activity, 24), Gravity.CENTER)
            }
            HomeController.bindEngineLogo(logo, engine, palette)
            tile.addView(logo)
            row.addView(tile, 0)
            row.contentDescription = engine.displayName + if (isSelected) ", selected" else ""
            f.body.addView(row)
        }
        f.dialog.show()
    }

    /** The shared empty state: a big soft accent circle with [icon], a title and a line. */
    fun emptyState(activity: Activity, p: BrowserPalette, icon: Int, title: String, body: String): View =
        empty(activity, p, icon, title, body)

    /** Long-press a row for the link sheet (new tab, private tab, copy, share); closes this one. */
    private fun View.withLongPress(f: Frame, url: String, title: String, onLongPress: ((String, String) -> Unit)?): View {
        if (onLongPress == null) return this
        setOnLongClickListener {
            performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
            f.dialog.dismiss()
            onLongPress(url, title)
            true
        }
        return this
    }

    /** One step of a tab's back history: what the page was called and where it was. */
    class BackStep(val title: String, val url: String, val isSearch: Boolean)

    /**
     * The tab's back history, newest first (long-press on Back). [onPick] gets how many steps
     * back the tapped page is: 1 for the previous page.
     */
    fun showBackHistory(activity: Activity, p: BrowserPalette, current: BackStep?, steps: List<BackStep>, onPick: (Int) -> Unit) {
        val f = frame(activity, p, "Back history", fullHeight = steps.size > 6)
        if (current != null) {
            f.body.addView(Ui.text(activity, TextRole.LABEL, p.secondaryText, "You're on").apply {
                setPadding(Ui.dp(activity, 20), Ui.dp(activity, 4), Ui.dp(activity, 20), Ui.dp(activity, 2))
            })
            f.body.addView(linkRow(activity, p, current.title, current.url, if (current.isSearch) "Search" else null,
                fetchIcon = false, onOpen = { f.dialog.dismiss() }, onDelete = null).apply {
                background = Ui.rounded(p.activeRowBg, Ui.dp(activity, 16).toFloat())
                (layoutParams as? LinearLayout.LayoutParams)?.setMargins(Ui.dp(activity, 8), 0, Ui.dp(activity, 8), 0)
            })
            f.body.addView(Ui.text(activity, TextRole.LABEL, p.secondaryText, "Go back to").apply {
                setPadding(Ui.dp(activity, 20), Ui.dp(activity, 12), Ui.dp(activity, 20), Ui.dp(activity, 2))
            })
        }
        for ((i, step) in steps.withIndex()) {
            f.body.addView(linkRow(activity, p, step.title, step.url, if (step.isSearch) "Search" else null,
                fetchIcon = false, onOpen = {
                    f.dialog.dismiss()
                    onPick(i + 1)
                }, onDelete = null))
        }
        f.dialog.show()
    }

    private fun empty(activity: Activity, p: BrowserPalette, icon: Int, title: String, body: String): View =
        LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(Ui.dp(activity, 32), Ui.dp(activity, 28), Ui.dp(activity, 32), Ui.dp(activity, 36))
            // The empty state's icon in a large soft accent circle.
            addView(android.widget.FrameLayout(activity).apply {
                background = Ui.oval(p.accentSoftBg)
                layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 76), Ui.dp(activity, 76))
                addView(ImageView(activity).apply {
                    setImageResource(icon)
                    setColorFilter(p.accentColor)
                    layoutParams = android.widget.FrameLayout.LayoutParams(Ui.dp(activity, 32), Ui.dp(activity, 32), Gravity.CENTER)
                })
            })
            addView(Ui.text(activity, TextRole.HEADLINE, p.primaryText, title).apply {
                gravity = Gravity.CENTER
                setPadding(0, Ui.dp(activity, 16), 0, Ui.dp(activity, 6))
            })
            addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, body).apply { gravity = Gravity.CENTER })
        }

    private fun linkRow(
        activity: Activity,
        p: BrowserPalette,
        title: String,
        url: String,
        meta: String?,
        fetchIcon: Boolean,
        onOpen: () -> Unit,
        onDelete: (() -> Unit)?
    ): View {
        val host = SiteIcons.hostOf(url) ?: url
        val remove = ImageView(activity).apply {
            setImageResource(R.drawable.ic_close)
            setColorFilter(p.secondaryText)
            val pad = Ui.dp(activity, 11)
            setPadding(pad, pad, pad, pad)
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 40), Ui.dp(activity, 40))
            background = Ui.ripple(p, null, Ui.dp(activity, 20).toFloat())
            contentDescription = "Remove $host"
            setOnClickListener { onDelete?.invoke() }
        }
        val subtitle = if (meta != null) "$host  ·  $meta" else host
        val row = Ui.row(activity, p, null, title.ifBlank { host }, subtitle, if (onDelete != null) remove else null, onClick = onOpen)
        row.setPadding(Ui.dp(activity, 16), Ui.dp(activity, 8), Ui.dp(activity, 6), Ui.dp(activity, 8))
        // The site's logo on a small rounded tile, like the start page shortcuts.
        val tile = android.widget.FrameLayout(activity).apply {
            background = Ui.rounded(p.controlBg, Ui.dp(activity, 12).toFloat())
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 42), Ui.dp(activity, 42)).apply {
                marginEnd = Ui.dp(activity, 14)
            }
        }
        val icon = ImageView(activity).apply {
            layoutParams = android.widget.FrameLayout.LayoutParams(Ui.dp(activity, 24), Ui.dp(activity, 24), Gravity.CENTER)
        }
        SiteIcons.bind(icon, url, null, title.ifBlank { host }, p, fetch = fetchIcon)
        tile.addView(icon)
        row.addView(tile, 0)
        return row
    }

    private fun dayLabel(ts: Long): String {
        val now = Calendar.getInstance()
        val then = Calendar.getInstance().apply { timeInMillis = ts }
        val sameYear = now.get(Calendar.YEAR) == then.get(Calendar.YEAR)
        val dayDiff = now.get(Calendar.DAY_OF_YEAR) - then.get(Calendar.DAY_OF_YEAR)
        return when {
            sameYear && dayDiff == 0 -> "Today"
            sameYear && dayDiff == 1 -> "Yesterday"
            else -> DateFormat.getDateInstance(DateFormat.MEDIUM).format(Date(ts))
        }
    }

    private fun timeLabel(ts: Long): String = DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(ts))
}
