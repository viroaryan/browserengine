package com.nirvana.browser

import android.app.Activity
import android.content.Intent
import android.content.res.Configuration
import android.os.Build
import android.os.Bundle
import android.text.Editable
import android.text.TextWatcher
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.animation.DecelerateInterpolator
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.SeekBar
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.appcompat.app.AppCompatDelegate
import androidx.appcompat.widget.SwitchCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.nirvana.browser.data.BrowserPrefs
import com.nirvana.browser.data.BrowserStorage
import com.nirvana.browser.data.SearchEngine
import com.nirvana.browser.ui.home.HomeController
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.BrowserTheme
import com.nirvana.browser.ui.theme.TextRole

/**
 * Settings, built in code from one row kit so every row has the same height, type and touch
 * feedback. Opens by growing out of the menu row that was tapped (see MainActivity) and closes
 * by shrinking back.
 *
 * Changes are written to [BrowserPrefs] immediately; actions that need a live engine (clearing
 * cookies, adding a filter rule, opening a link) are handed back to MainActivity as result extras.
 */
class SettingsActivity : AppCompatActivity() {

    companion object {
        const val EXTRA_CLEAR_COOKIES = "clear_cookies"
        const val EXTRA_CLEAR_STORAGE = "clear_storage"
        const val EXTRA_CLEAR_CACHE = "clear_cache"
        const val EXTRA_NEW_AD_RULE = "new_ad_rule"
        const val EXTRA_OPEN_URL = "open_url"

        /** Where row dividers start: past the 16dp padding, 32dp icon well and 16dp gap. */
        private const val DIVIDER_INSET = 64
        private const val WEBSITE = "https://web.arivna.com"
        private const val SOURCE = "https://github.com/viroaryan/browserengine"
        private const val INSTAGRAM = "https://www.instagram.com/viro.coder.aryan/"
    }

    private lateinit var prefs: BrowserPrefs
    private lateinit var storage: BrowserStorage
    private lateinit var pal: BrowserPalette

    private var clearCookiesRequested = false
    private var clearStorageRequested = false
    private var clearCacheRequested = false
    private var addedAdRule: String? = null
    private var openUrl: String? = null

    private lateinit var root: LinearLayout
    private lateinit var column: LinearLayout
    private var query = ""
    private var scrollY = 0

    /** A row plus the words a search should find it by. */
    private class Entry(val view: View, val words: String, val divider: View?)
    private class Section(val header: View, val card: View, val entries: List<Entry>)

    private val sections = mutableListOf<Section>()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        BrowserTheme.applyAccentTheme(this)
        prefs = BrowserPrefs(this)
        storage = BrowserStorage(this)

        if (Build.VERSION.SDK_INT >= 34) {
            overrideActivityTransition(OVERRIDE_TRANSITION_CLOSE, R.anim.settings_hold, R.anim.settings_close)
        }

        root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        setContentView(root)
        val minTop = Ui.dp(this, 24)
        ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout())
            v.setPadding(bars.left, bars.top.coerceAtLeast(minTop), bars.right, 0)
            column.setPadding(column.paddingLeft, column.paddingTop, column.paddingRight, bars.bottom + Ui.dp(this, 32))
            insets
        }

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() = finishWithResult()
        })

        build()
        if (savedInstanceState == null) playEntrance()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        rebuild()
    }

    private fun rebuild() {
        val scroller = root.findViewWithTag<ScrollView>("scroll")
        scrollY = scroller?.scrollY ?: 0
        build()
        root.findViewWithTag<ScrollView>("scroll")?.post {
            root.findViewWithTag<ScrollView>("scroll")?.scrollTo(0, scrollY)
        }
        ViewCompat.requestApplyInsets(root)
    }

    /** Rows settle into place just after the window has grown open. */
    /** The top card and each section rise into place one after another. */
    private fun playEntrance() {
        val rise = Ui.dp(this, 18).toFloat()
        for (i in 0 until column.childCount) {
            val v = column.getChildAt(i)
            if (v.visibility != View.VISIBLE) continue
            v.alpha = 0f
            v.translationY = rise
            v.animate().alpha(1f).translationY(0f).setStartDelay(90L + 28L * i.coerceAtMost(12)).setDuration(320)
                .setInterpolator(DecelerateInterpolator(2f)).start()
        }
    }

    // ---- layout ---------------------------------------------------------------------------

    private fun build() {
        pal = BrowserTheme.resolveForContext(this, prefs.appTheme, isIncognito = false)
        val pageBg = Ui.groupedPageBg(pal)
        Ui.setSystemBarColors(window, status = pageBg, navigation = pageBg)
        WindowInsetsControllerCompat(window, window.decorView).apply {
            isAppearanceLightStatusBars = !pal.isDark
            isAppearanceLightNavigationBars = !pal.isDark
        }
        root.removeAllViews()
        root.setBackgroundColor(pageBg)
        sections.clear()

        root.addView(header())
        root.addView(searchField())

        column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 4), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 32))
        }
        val scroll = ScrollView(this).apply {
            tag = "scroll"
            isVerticalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_NEVER
            addView(column)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f)
        }
        root.addView(scroll)

        column.addView(heroCard())
        if (!isDefaultBrowser()) column.addView(defaultBrowserCard())
        searchSection()
        appearanceSection()
        privacySection()
        siteSection()
        aboutSection()
        column.addView(emptyState())
        applyFilter()
    }

    private fun header(): View = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        setPadding(Ui.dp(this@SettingsActivity, 8), Ui.dp(this@SettingsActivity, 4), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 4))
        val back = ImageView(this@SettingsActivity).apply {
            setImageResource(R.drawable.ic_back)
            setColorFilter(pal.primaryText)
            val pad = Ui.dp(this@SettingsActivity, 12)
            setPadding(pad, pad, pad, pad)
            layoutParams = LinearLayout.LayoutParams(Ui.dp(this@SettingsActivity, 48), Ui.dp(this@SettingsActivity, 48))
            background = Ui.ripple(pal, Ui.oval(pal.surfaceBg), Ui.dp(this@SettingsActivity, 24).toFloat())
            contentDescription = "Back"
            setOnClickListener { finishWithResult() }
        }
        addView(back)
        addView(Ui.text(this@SettingsActivity, TextRole.TITLE, pal.primaryText, "Settings").apply {
            setPadding(Ui.dp(this@SettingsActivity, 12), 0, 0, 0)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 28f)
            typeface = com.nirvana.browser.ui.theme.Type.face(this@SettingsActivity, 700)
            letterSpacing = -0.02f
        })
    }

    private fun searchField(): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = Ui.rounded(pal.surfaceBg, Ui.dp(this@SettingsActivity, 24).toFloat(), pal.borderColor, maxOf(1, Ui.dp(this@SettingsActivity, 0.7f)))
            setPadding(Ui.dp(this@SettingsActivity, 16), 0, Ui.dp(this@SettingsActivity, 8), 0)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, Ui.dp(this@SettingsActivity, 48)).apply {
                setMargins(Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 6), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 10))
            }
        }
        box.addView(Ui.icon(this, R.drawable.ic_search, 20, pal.secondaryText))
        val field = EditText(this).apply {
            hint = "Search settings"
            setText(query)
            background = null
            setSingleLine()
            setTextColor(pal.primaryText)
            setHintTextColor(pal.secondaryText)
            com.nirvana.browser.ui.theme.Type.apply(this, TextRole.BODY)
            setPadding(Ui.dp(this@SettingsActivity, 12), 0, Ui.dp(this@SettingsActivity, 4), 0)
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f)
            addTextChangedListener(object : TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
                override fun onTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
                override fun afterTextChanged(s: Editable?) {
                    query = s?.toString()?.trim() ?: ""
                    applyFilter()
                }
            })
        }
        box.addView(field)
        return box
    }

    private fun emptyState(): View = Ui.text(this, TextRole.SUPPORTING, pal.secondaryText, "").apply {
        tag = "empty"
        gravity = Gravity.CENTER
        setPadding(0, Ui.dp(this@SettingsActivity, 48), 0, 0)
        visibility = View.GONE
    }

    // ---- building blocks ------------------------------------------------------------------

    private inner class SectionBuilder(title: String, val well: Int?) {
        val header: TextView = Ui.text(this@SettingsActivity, TextRole.LABEL, pal.secondaryText, title).apply {
            setPadding(Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 20), 0, Ui.dp(this@SettingsActivity, 8))
        }
        val card: LinearLayout = Ui.card(this@SettingsActivity, pal)
        val entries = mutableListOf<Entry>()

        fun add(view: View, words: String) {
            val divider = if (entries.isEmpty()) null else Ui.insetDivider(this@SettingsActivity, pal, DIVIDER_INSET).also { card.addView(it) }
            card.addView(view)
            entries += Entry(view, words.lowercase(), divider)
        }

        fun done() {
            column.addView(header)
            column.addView(card)
            sections += Section(header, card, entries.toList())
        }
    }

    private fun section(title: String, well: Int? = null, body: SectionBuilder.() -> Unit) {
        SectionBuilder(title, well).apply(body).done()
    }

    private fun SectionBuilder.toggle(
        icon: Int,
        title: String,
        subtitle: String?,
        get: () -> Boolean,
        set: (Boolean) -> Unit,
        extraWords: String = "",
        wellColor: Int? = well
    ) {
        val sw: SwitchCompat = Ui.switch(this@SettingsActivity, pal, get())
        val row = Ui.row(this@SettingsActivity, pal, icon, title, subtitle, sw, iconWell = wellColor) {
            val next = !get()
            set(next)
            sw.isChecked = next
        }
        row.contentDescription = title
        add(row, "$title ${subtitle ?: ""} $extraWords")
    }

    private fun SectionBuilder.action(
        icon: Int,
        title: String,
        subtitle: String? = null,
        value: String? = null,
        color: Int = pal.primaryText,
        external: Boolean = false,
        extraWords: String = "",
        wellColor: Int? = well,
        onClick: () -> Unit
    ) {
        val trailing = if (external) {
            Ui.icon(this@SettingsActivity, R.drawable.ic_open_external, 18, pal.secondaryText)
        } else {
            Ui.valueTrailing(this@SettingsActivity, pal, value)
        }
        val row = Ui.row(this@SettingsActivity, pal, icon, title, subtitle, trailing, titleColor = color,
            iconTint = color, iconWell = wellColor, onClick = onClick)
        add(row, "$title ${subtitle ?: ""} ${value ?: ""} $extraWords")
    }

    // ---- sections -------------------------------------------------------------------------

    private fun searchSection() = section("Search", Ui.Wells.BLUE) {
        val list = LinearLayout(this@SettingsActivity).apply { orientation = LinearLayout.VERTICAL }
        fun render() {
            list.removeAllViews()
            for ((i, engine) in SearchEngine.values().withIndex()) {
                if (i > 0) list.addView(Ui.insetDivider(this@SettingsActivity, pal, DIVIDER_INSET))
                val logo = ImageView(this@SettingsActivity).apply {
                    // Centred in the same 32dp column as the other rows' icon wells.
                    layoutParams = LinearLayout.LayoutParams(Ui.dp(this@SettingsActivity, 24), Ui.dp(this@SettingsActivity, 24)).apply {
                        marginStart = Ui.dp(this@SettingsActivity, 4)
                        marginEnd = Ui.dp(this@SettingsActivity, 20)
                    }
                }
                HomeController.bindEngineLogo(logo, engine, pal)
                val selected = engine == prefs.searchEngine
                val check = Ui.icon(this@SettingsActivity, R.drawable.ic_check, 20, pal.accentColor).apply {
                    visibility = if (selected) View.VISIBLE else View.INVISIBLE
                }
                val row = Ui.row(this@SettingsActivity, pal, null, engine.displayName, engine.note, check) {
                    prefs.searchEngine = engine
                    render()
                }
                row.addView(logo, 0)
                row.contentDescription = engine.displayName + if (selected) ", selected" else ""
                list.addView(row)
            }
        }
        render()
        val title = Ui.text(this@SettingsActivity, TextRole.SUPPORTING, pal.secondaryText, "Search engine used from the address bar").apply {
            setPadding(Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 14), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 2))
        }
        val block = LinearLayout(this@SettingsActivity).apply {
            orientation = LinearLayout.VERTICAL
            addView(title)
            addView(list)
        }
        add(block, "search engine google duckduckgo bing brave ecosia default")
        toggle(
            R.drawable.ic_sparkle_search,
            "Simple results fallback",
            "When a search site blocks static requests, use Nirvana's native SSR SERP cards instead",
            { prefs.smartSearchFallback }, { prefs.smartSearchFallback = it },
            "javascript google results"
        )
        val cseConfigured = prefs.hasGoogleCustomSearchConfig()
        action(
            R.drawable.ic_search,
            "Google Custom Search API (Optional)",
            if (cseConfigured) {
                "Using official Google Programmable Search JSON API natively in Nirvana"
            } else {
                "Optional: add free Google API Key & Search Engine ID (cx) for native ad-free Google SERPs"
            },
            value = if (cseConfigured) "Active" else "Not set",
            extraWords = "google api key cx custom search programmable json"
        ) { showGoogleCustomSearchDialog() }
    }

    private fun appearanceSection() = section("Appearance", Ui.Wells.VIOLET) {
        add(themePicker(), "theme light dark system paper appearance colour color mode")
        add(accentPicker(), "accent colour color indigo ocean teal rose amber violet")
        toggle(
            R.drawable.ic_dark_mode,
            "Dark web pages",
            "Darken pages that only come in a light design",
            { prefs.forceDarkWeb }, { prefs.forceDarkWeb = it },
            "night"
        )
        add(textSizeRow(), "text size zoom font bigger smaller")
        toggle(
            R.drawable.ic_grid,
            "Shortcuts on the start page",
            null,
            { prefs.showShortcuts }, { prefs.showShortcuts = it },
            "speed dial home"
        )
        toggle(
            R.drawable.ic_layout_bottom,
            "Bottom toolbar",
            "Back, forward, start page, bookmark and reload at the bottom of the screen",
            { prefs.showBottomBar }, { prefs.showBottomBar = it },
            "navigation bar"
        )
    }

    private fun privacySection() = section("Privacy and security", Ui.Wells.GREEN) {
        toggle(
            R.drawable.ic_shield,
            "Block ads and trackers",
            "Checks every request against the built-in filter list",
            { prefs.adBlockEnabled }, { prefs.adBlockEnabled = it },
            "adblock shield protection"
        )
        val rules = prefs.getCustomAdRules().size
        action(
            R.drawable.ic_filter,
            "Custom filter rules",
            if (rules == 0) "Block more with your own rules" else if (rules == 1) "1 rule added" else "$rules rules added",
            extraWords = "adblock filter rule"
        ) { showAddRuleDialog() }
        toggle(
            R.drawable.ic_lock,
            "HTTPS-only mode",
            "Always ask for the secure version of a site",
            { prefs.httpsOnly }, { prefs.httpsOnly = it },
            "secure ssl tls"
        )
        toggle(
            R.drawable.ic_eye_off,
            "Ask sites not to track you",
            "Sends the Do Not Track signal. Sites may ignore it.",
            { prefs.doNotTrack }, { prefs.doNotTrack = it },
            "dnt do not track"
        )
        action(
            R.drawable.ic_trash,
            "Clear browsing data",
            "History, cookies, site storage, cached images",
            color = pal.dangerColor,
            extraWords = "delete history cookies cache",
            wellColor = Ui.Wells.RED
        ) { showClearDataDialog() }
    }

    private fun siteSection() = section("Sites", Ui.Wells.ORANGE) {
        toggle(
            R.drawable.ic_code,
            "JavaScript",
            "Let sites run scripts. Many pages need this to work.",
            { prefs.jsEnabled }, { prefs.jsEnabled = it },
            "js scripts"
        )
        toggle(
            R.drawable.ic_desktop,
            "Desktop site by default",
            "Ask for the version of a site made for computers",
            { prefs.desktopModeDefault }, { prefs.desktopModeDefault = it },
            "user agent"
        )
    }

    private fun aboutSection() = section("About", Ui.Wells.SLATE) {
        add(aboutHeader(), "about nirvana version")
        action(R.drawable.ic_info, "How Nirvana works",
            "Its own HTML parser, CSS, layout, SVG and painting, written in Rust", extraWords = "engine rust",
            wellColor = Ui.Wells.INDIGO) {
            showHowItWorks()
        }
        action(R.drawable.ic_globe, "Project website", "web.arivna.com", external = true, wellColor = Ui.Wells.TEAL) { openLink(WEBSITE) }
        action(R.drawable.ic_site_github, "Source code", "github.com/viroaryan/browserengine", external = true) { openLink(SOURCE) }
        action(R.drawable.ic_instagram, "Instagram", "@viro.coder.aryan", external = true, wellColor = Ui.Wells.PINK) { openLink(INSTAGRAM) }
        action(R.drawable.ic_scale, "Open-source licences", extraWords = "license notice") { showLicences() }
    }

    // ---- custom rows ----------------------------------------------------------------------

    /** Accent colour: a row of colour dots with a ring and tick on the chosen one. */
    private fun accentPicker(): View {
        fun dp(v: Int) = Ui.dp(this, v)
        val wrap = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(14), dp(16), dp(16))
        }
        wrap.addView(Ui.text(this, TextRole.BODY, pal.primaryText, "Accent colour"))
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                topMargin = dp(12)
            }
        }
        for (a in BrowserTheme.ACCENTS) {
            val selected = prefs.accent == a.key
            val color = if (pal.isDark) a.dark else a.light
            val cell = FrameLayout(this).apply {
                layoutParams = LinearLayout.LayoutParams(0, dp(48), 1f)
                isClickable = true
                contentDescription = "${a.label} accent" + if (selected) ", selected" else ""
                setOnClickListener {
                    if (prefs.accent == a.key) return@setOnClickListener
                    prefs.accent = a.key
                    BrowserTheme.applyAccentTheme(this@SettingsActivity)
                    rebuild()
                }
            }
            val ring = FrameLayout(this).apply {
                background = if (selected) Ui.rounded(0, dp(22).toFloat(), color, dp(2)) else null
                layoutParams = FrameLayout.LayoutParams(dp(44), dp(44), Gravity.CENTER)
            }
            ring.addView(View(this).apply {
                background = android.graphics.drawable.GradientDrawable(
                    android.graphics.drawable.GradientDrawable.Orientation.TL_BR,
                    intArrayOf(color, if (pal.isDark) a.endDark else a.endLight)
                ).apply { shape = android.graphics.drawable.GradientDrawable.OVAL }
                layoutParams = FrameLayout.LayoutParams(dp(34), dp(34), Gravity.CENTER)
            })
            if (selected) {
                ring.addView(ImageView(this).apply {
                    setImageResource(R.drawable.ic_check)
                    setColorFilter(if (pal.isDark) 0xFF0F1420.toInt() else android.graphics.Color.WHITE)
                    layoutParams = FrameLayout.LayoutParams(dp(18), dp(18), Gravity.CENTER)
                })
            }
            cell.addView(ring)
            Ui.pressScale(cell, 0.9f)
            row.addView(cell)
        }
        wrap.addView(row)
        return wrap
    }

    private fun themePicker(): View {
        val wrap = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 14), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 16))
        }
        wrap.addView(Ui.text(this, TextRole.BODY, pal.primaryText, "Theme"))
        // Each theme as a little picture of the browser in it, so the choice is visual.
        val track = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                topMargin = Ui.dp(this@SettingsActivity, 12)
            }
        }
        val modes = BrowserTheme.SUPPORTED_MODES
        for ((i, pair) in modes.withIndex()) {
            val (label, mode) = pair
            val selected = prefs.appTheme == mode
            val cell = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER_HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                    if (i < modes.lastIndex) marginEnd = Ui.dp(this@SettingsActivity, 10)
                }
                isClickable = true
                contentDescription = "$label theme" + if (selected) ", selected" else ""
                setOnClickListener {
                    if (prefs.appTheme == mode) return@setOnClickListener
                    prefs.appTheme = mode
                    AppCompatDelegate.setDefaultNightMode(BrowserTheme.nightModeFor(mode))
                    rebuild()
                }
            }
            val ring = FrameLayout(this).apply {
                val r = Ui.dp(this@SettingsActivity, 16).toFloat()
                background = if (selected) {
                    Ui.rounded(0, r, pal.accentColor, Ui.dp(this@SettingsActivity, 2))
                } else {
                    Ui.rounded(0, r, pal.borderColor, maxOf(1, Ui.dp(this@SettingsActivity, 0.8f)))
                }
                val pad = Ui.dp(this@SettingsActivity, 3)
                setPadding(pad, pad, pad, pad)
                layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, Ui.dp(this@SettingsActivity, 92))
            }
            ring.addView(themePreview(mode), FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            cell.addView(ring)
            cell.addView(Ui.text(this, if (selected) TextRole.BODY_STRONG else TextRole.SUPPORTING,
                if (selected) pal.accentColor else pal.secondaryText, label, 1).apply {
                gravity = Gravity.CENTER
                setPadding(0, Ui.dp(this@SettingsActivity, 8), 0, 0)
            })
            track.addView(cell)
        }
        wrap.addView(track)
        return wrap
    }

    /**
     * A miniature browser in [mode]'s palette: toolbar with an address pill, two lines of
     * page text and an accent button. "System" shows the light and dark halves side by side.
     */
    private fun themePreview(mode: String): View {
        val r = Ui.dp(this, 13).toFloat()
        if (mode == "system") {
            return LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                background = Ui.rounded(0, r)
                clipToOutline = true
                addView(miniBrowser(BrowserTheme.withAccent(BrowserTheme.resolvePalette("light", false), prefs.accent), 0f),
                    LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f))
                addView(miniBrowser(BrowserTheme.withAccent(BrowserTheme.resolvePalette("dark", true), prefs.accent), 0f),
                    LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.MATCH_PARENT, 1f))
            }
        }
        return miniBrowser(BrowserTheme.withAccent(BrowserTheme.resolvePalette(mode, false), prefs.accent), r)
    }

    private fun miniBrowser(p: com.nirvana.browser.ui.theme.BrowserPalette, radius: Float): View {
        fun dp(v: Int) = Ui.dp(this, v)
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = Ui.rounded(p.backdropBase, radius)
            clipToOutline = true
            setPadding(dp(6), dp(7), dp(6), dp(6))
        }
        box.addView(View(this).apply {
            background = Ui.rounded(p.omniboxBg, dp(5).toFloat())
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(10))
        })
        for ((i, frac) in listOf(0.9f, 0.6f).withIndex()) {
            box.addView(View(this).apply {
                background = Ui.rounded(p.borderColor, dp(2).toFloat())
                layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, dp(5)).apply {
                    topMargin = dp(if (i == 0) 10 else 5)
                    marginEnd = ((1f - frac) * dp(48)).toInt()
                }
            })
        }
        box.addView(View(this).apply {
            background = Ui.accentGradient(p, dp(5).toFloat())
            layoutParams = LinearLayout.LayoutParams(dp(26), dp(10)).apply { topMargin = dp(9) }
        })
        return box
    }

    private fun textSizeRow(): View {
        val wrap = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 14), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 12))
        }
        val top = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        top.addView(FrameLayout(this).apply {
            background = Ui.rounded(Ui.Wells.VIOLET, Ui.dp(this@SettingsActivity, 9).toFloat())
            layoutParams = LinearLayout.LayoutParams(Ui.dp(this@SettingsActivity, 32), Ui.dp(this@SettingsActivity, 32)).apply {
                marginEnd = Ui.dp(this@SettingsActivity, 16)
            }
            addView(ImageView(this@SettingsActivity).apply {
                setImageResource(R.drawable.ic_text_size)
                setColorFilter(android.graphics.Color.WHITE)
                layoutParams = FrameLayout.LayoutParams(Ui.dp(this@SettingsActivity, 18), Ui.dp(this@SettingsActivity, 18), Gravity.CENTER)
            })
        })
        top.addView(Ui.text(this, TextRole.BODY, pal.primaryText, "Text size").apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        val value = Ui.text(this, TextRole.BODY_STRONG, pal.primaryText, "${prefs.textZoomPercent}%")
        top.addView(value)
        wrap.addView(top)

        val sample = Ui.text(this, TextRole.SUPPORTING, pal.secondaryText,
            "Web pages will show text at this size.").apply {
            setPadding(Ui.dp(this@SettingsActivity, 48), Ui.dp(this@SettingsActivity, 8), 0, 0)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f * prefs.textZoomPercent / 100f)
        }
        wrap.addView(sample)

        val seek = SeekBar(this).apply {
            max = 10
            progress = ((prefs.textZoomPercent - 60) / 10).coerceIn(0, 10)
            progressTintList = android.content.res.ColorStateList.valueOf(pal.accentColor)
            thumbTintList = android.content.res.ColorStateList.valueOf(pal.accentColor)
            progressBackgroundTintList = android.content.res.ColorStateList.valueOf(pal.borderColor)
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                topMargin = Ui.dp(this@SettingsActivity, 10)
                marginStart = Ui.dp(this@SettingsActivity, 32)
            }
            contentDescription = "Text size"
            setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
                override fun onProgressChanged(sb: SeekBar?, p: Int, fromUser: Boolean) {
                    val pct = 60 + p * 10
                    value.text = getString(R.string.percent_value, pct)
                    sample.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f * pct / 100f)
                    if (fromUser) prefs.textZoomPercent = pct
                }
                override fun onStartTrackingTouch(sb: SeekBar?) {}
                override fun onStopTrackingTouch(sb: SeekBar?) {}
            })
        }
        wrap.addView(seek)
        return wrap
    }

    /**
     * The card at the top of Settings: the app in an accent-to-violet gradient, with the
     * engine it carries and whether ad blocking is on.
     */
    private val defaultRoleRequest = registerForActivityResult(
        androidx.activity.result.contract.ActivityResultContracts.StartActivityForResult()
    ) { rebuild() }

    private var wasDefault: Boolean? = null

    override fun onResume() {
        super.onResume()
        // Coming back from the system's default apps screen: drop the card once it's done.
        val now = isDefaultBrowser()
        if (wasDefault != null && wasDefault != now) rebuild()
        wasDefault = now
    }

    /** True when links from other apps open in Nirvana. */
    private fun isDefaultBrowser(): Boolean {
        if (Build.VERSION.SDK_INT >= 29) {
            val rm = getSystemService(android.app.role.RoleManager::class.java)
            if (rm != null && rm.isRoleAvailable(android.app.role.RoleManager.ROLE_BROWSER)) {
                return rm.isRoleHeld(android.app.role.RoleManager.ROLE_BROWSER)
            }
        }
        val probe = Intent(Intent.ACTION_VIEW, android.net.Uri.parse("https://example.com"))
        @Suppress("DEPRECATION")
        val info = packageManager.resolveActivity(probe, android.content.pm.PackageManager.MATCH_DEFAULT_ONLY)
        return info?.activityInfo?.packageName == packageName
    }

    private fun askToBeDefault() {
        if (Build.VERSION.SDK_INT >= 29) {
            val rm = getSystemService(android.app.role.RoleManager::class.java)
            if (rm != null && rm.isRoleAvailable(android.app.role.RoleManager.ROLE_BROWSER)) {
                try {
                    defaultRoleRequest.launch(rm.createRequestRoleIntent(android.app.role.RoleManager.ROLE_BROWSER))
                    return
                } catch (_: android.content.ActivityNotFoundException) {
                }
            }
        }
        try {
            startActivity(Intent(android.provider.Settings.ACTION_MANAGE_DEFAULT_APPS_SETTINGS))
        } catch (_: android.content.ActivityNotFoundException) {
            notice("Open your phone's Settings, Apps, Default apps to choose Nirvana")
        }
    }

    /** "Open links in Nirvana": shown until Nirvana is the phone's default browser. */
    private fun defaultBrowserCard(): View {
        fun dp(v: Int) = Ui.dp(this, v)
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            val r = dp(20).toFloat()
            background = Ui.ripple(pal, Ui.rounded(pal.surfaceBg, r, pal.borderColor, dp(1)), r)
            setPadding(dp(14), dp(12), dp(12), dp(12))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                topMargin = dp(10)
                bottomMargin = dp(2)
            }
            isClickable = true
            contentDescription = "Make Nirvana your default browser"
            setOnClickListener { askToBeDefault() }
        }
        card.addView(FrameLayout(this).apply {
            background = Ui.rounded(Ui.Wells.GREEN, dp(12).toFloat())
            layoutParams = LinearLayout.LayoutParams(dp(40), dp(40)).apply { marginEnd = dp(12) }
            addView(ImageView(this@SettingsActivity).apply {
                setImageResource(R.drawable.ic_globe)
                setColorFilter(android.graphics.Color.WHITE)
                layoutParams = FrameLayout.LayoutParams(dp(20), dp(20), Gravity.CENTER)
            })
        })
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        col.addView(Ui.text(this, TextRole.BODY_STRONG, pal.primaryText, "Make Nirvana your default browser"))
        col.addView(Ui.text(this, TextRole.SUPPORTING, pal.secondaryText, "Links from other apps open here, with the shield on.").apply {
            setPadding(0, dp(2), 0, 0)
        })
        card.addView(col)
        card.addView(Ui.text(this, TextRole.LABEL, pal.accentColor, "Set", 1).apply {
            setPadding(dp(12), dp(8), dp(6), dp(8))
        })
        Ui.pressScale(card, 0.98f)
        return card
    }

    private fun heroCard(): View {
        fun dp(v: Int) = Ui.dp(this, v)
        val white = android.graphics.Color.WHITE
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = Ui.accentGradient(pal, dp(24).toFloat())
            elevation = dp(6).toFloat()
            Ui.tintShadow(this, pal)
            setPadding(dp(18), dp(18), dp(18), dp(18))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                topMargin = dp(6)
                bottomMargin = dp(4)
            }
        }
        val badge = FrameLayout(this).apply {
            background = Ui.oval(white)
            layoutParams = LinearLayout.LayoutParams(dp(52), dp(52)).apply { marginEnd = dp(14) }
            addView(ImageView(this@SettingsActivity).apply {
                setImageResource(R.drawable.ic_nirvana_emblem)
                layoutParams = FrameLayout.LayoutParams(dp(32), dp(32), Gravity.CENTER)
            })
        }
        card.addView(badge)
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        col.addView(Ui.text(this, TextRole.HEADLINE, white, "Nirvana Browser"))
        col.addView(Ui.text(this, TextRole.SUPPORTING, androidx.core.graphics.ColorUtils.setAlphaComponent(white, 0xD9),
            engineLabel(), 2).apply { setPadding(0, dp(3), 0, 0) })
        card.addView(col)
        val on = prefs.adBlockEnabled
        card.addView(LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = Ui.rounded(androidx.core.graphics.ColorUtils.setAlphaComponent(white, 0x33), dp(14).toFloat())
            setPadding(dp(10), dp(6), dp(12), dp(6))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                marginStart = dp(10)
            }
            addView(ImageView(this@SettingsActivity).apply {
                setImageResource(if (on) R.drawable.ic_shield else R.drawable.ic_shield_off)
                setColorFilter(white)
                layoutParams = LinearLayout.LayoutParams(dp(15), dp(15)).apply { marginEnd = dp(5) }
            })
            addView(Ui.text(this@SettingsActivity, TextRole.CAPTION, white, if (on) "Shield on" else "Shield off", 1))
            contentDescription = if (on) "Ad and tracker blocking is on" else "Ad and tracker blocking is off"
        })
        return card
    }

    private fun aboutHeader(): View = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        setPadding(Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 16), Ui.dp(this@SettingsActivity, 16))
        addView(Ui.icon(this@SettingsActivity, R.drawable.ic_nirvana_emblem, 44, null).apply {
            (layoutParams as LinearLayout.LayoutParams).marginEnd = Ui.dp(this@SettingsActivity, 14)
        })
        val col = LinearLayout(this@SettingsActivity).apply { orientation = LinearLayout.VERTICAL }
        col.addView(Ui.text(this@SettingsActivity, TextRole.HEADLINE, pal.primaryText, "Nirvana"))
        val label = versionLabel()
        col.addView(Ui.text(this@SettingsActivity, TextRole.SUPPORTING, pal.secondaryText, label).apply {
            setPadding(0, Ui.dp(this@SettingsActivity, 3), 0, 0)
        })
        addView(col)
        // Long-press copies the exact build, for bug reports.
        contentDescription = "Nirvana. ${label.replace('\n', ' ')}. Long-press to copy."
        setOnLongClickListener {
            val cm = getSystemService(android.content.ClipboardManager::class.java)
            cm?.setPrimaryClip(android.content.ClipData.newPlainText("Nirvana version", label.replace('\n', ' ')))
            notice("Version copied")
            true
        }
    }

    /** e.g. "Version 1.214.0 (build 214) · a1b2c3d · 2026-12-12 18:40". */
    private fun versionLabel(): String = try {
        val info = packageManager.getPackageInfo(packageName, 0)
        @Suppress("DEPRECATION")
        val code = if (Build.VERSION.SDK_INT >= 28) info.longVersionCode else info.versionCode.toLong()
        "Version ${info.versionName} (build $code)\n${BuildConfig.GIT_HASH} · built ${BuildConfig.BUILD_TIME}\n${engineLabel()}"
    } catch (_: Exception) {
        "Version ${BuildConfig.GIT_HASH}\n${engineLabel()}"
    }

    /**
     * The engine library's own commit. The app and the engine are built separately, so an
     * APK can carry an old `libnirvana_engine.so`: this line says so instead of hiding it.
     */
    private fun engineLabel(): String = when (val e = com.nirvana.browser.engine.EngineInfo.state()) {
        is com.nirvana.browser.engine.EngineInfo.State.Built ->
            if (com.nirvana.browser.engine.EngineInfo.sameCommit(e.commit, BuildConfig.GIT_HASH)) {
                "Engine ${e.id}"
            } else {
                "Engine ${e.id} (older than the app, rebuild it)"
            }
        com.nirvana.browser.engine.EngineInfo.State.Old -> "Engine: an old build from before Jan 2027, rebuild it"
        com.nirvana.browser.engine.EngineInfo.State.Missing -> "Engine: not in this APK"
    }

    private val notices by lazy {
        com.nirvana.browser.ui.chrome.NoticePill(this, findViewById(android.R.id.content))
    }

    /** A short confirmation in the app's pill (instead of a system toast). */
    private fun notice(text: CharSequence) {
        notices.show(text, pal, bottomMarginDp = 28)
    }

    // ---- search filter --------------------------------------------------------------------

    private fun applyFilter() {
        val q = query.lowercase()
        var anyVisible = false
        for (s in sections) {
            var first = true
            var visibleInSection = 0
            for (e in s.entries) {
                val show = q.isEmpty() || q.split(' ').all { it.isEmpty() || e.words.contains(it) }
                e.view.visibility = if (show) View.VISIBLE else View.GONE
                e.divider?.visibility = if (show && !first) View.VISIBLE else View.GONE
                if (show) {
                    first = false
                    visibleInSection++
                }
            }
            val vis = if (visibleInSection > 0) View.VISIBLE else View.GONE
            s.header.visibility = vis
            s.card.visibility = vis
            if (visibleInSection > 0) anyVisible = true
        }
        column.findViewWithTag<TextView>("empty")?.apply {
            text = getString(R.string.settings_no_match, query)
            visibility = if (anyVisible) View.GONE else View.VISIBLE
        }
    }

    // ---- dialogs --------------------------------------------------------------------------

    private fun showAddRuleDialog() {
        val input = EditText(this).apply {
            hint = "||ads.example.com^  or  ##.ad-banner"
            setSingleLine()
            com.nirvana.browser.ui.theme.Type.apply(this, TextRole.BODY)
        }
        val box = FrameLayout(this).apply {
            setPadding(Ui.dp(this@SettingsActivity, 24), Ui.dp(this@SettingsActivity, 8), Ui.dp(this@SettingsActivity, 24), 0)
            addView(input)
        }
        AlertDialog.Builder(this)
            .setTitle("Add a filter rule")
            .setMessage("Uses the same syntax as common ad-block lists. Network rules start with ||, element rules with ##.")
            .setView(box)
            .setPositiveButton("Add rule") { _, _ ->
                val rule = input.text.toString().trim()
                if (rule.isNotEmpty()) {
                    prefs.addCustomAdRule(rule)
                    addedAdRule = rule
                    notice("Rule added")
                    rebuild()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun showGoogleCustomSearchDialog() {
        val pad = Ui.dp(this, 24)
        val container = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, Ui.dp(this@SettingsActivity, 10), pad, 0)
        }
        val keyInput = EditText(this).apply {
            hint = "Google API Key (AIza...)"
            setText(prefs.googleCseApiKey)
            setSingleLine()
            com.nirvana.browser.ui.theme.Type.apply(this, TextRole.BODY)
        }
        val cxInput = EditText(this).apply {
            hint = "Programmable Search Engine ID (cx)"
            setText(prefs.googleCseCx)
            setSingleLine()
            com.nirvana.browser.ui.theme.Type.apply(this, TextRole.BODY)
        }
        container.addView(keyInput)
        container.addView(cxInput)

        AlertDialog.Builder(this)
            .setTitle("Google Custom Search API")
            .setMessage("Enter credentials from Google Programmable Search Engine (programmablesearchengine.google.com) for ad-free native Google SERPs directly inside Nirvana's independent Rust engine.")
            .setView(container)
            .setPositiveButton("Save") { _, _ ->
                prefs.googleCseApiKey = keyInput.text.toString().trim()
                prefs.googleCseCx = cxInput.text.toString().trim()
                notice(if (prefs.hasGoogleCustomSearchConfig()) "Google Custom Search API enabled" else "Cleared API credentials")
                rebuild()
            }
            .setNeutralButton("Clear") { _, _ ->
                prefs.googleCseApiKey = ""
                prefs.googleCseCx = ""
                notice("Cleared Google API credentials")
                rebuild()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun showClearDataDialog() {
        val items = arrayOf("History", "Cookies and site data", "Site storage (localStorage)", "Cached images")
        val checked = booleanArrayOf(true, true, true, true)
        AlertDialog.Builder(this)
            .setTitle("Clear browsing data")
            .setMultiChoiceItems(items, checked) { _, which, isChecked -> checked[which] = isChecked }
            .setPositiveButton("Clear data") { _, _ ->
                if (checked[0]) storage.clearHistory()
                if (checked[1]) clearCookiesRequested = true
                if (checked[2]) clearStorageRequested = true
                if (checked[3]) clearCacheRequested = true
                notice("Browsing data cleared")
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun showHowItWorks() {
        AlertDialog.Builder(this)
            .setTitle("How Nirvana works")
            .setMessage(
                "Nirvana does not use Android's WebView, Chromium or WebKit. Pages go through an " +
                    "engine written from scratch in Rust:\n\n" +
                    "1. Download the page\n" +
                    "2. Parse the HTML into a document tree\n" +
                    "3. Work out which CSS rules apply to each element\n" +
                    "4. Lay out every box on the screen\n" +
                    "5. Paint text, images and SVG into pixels\n\n" +
                    "JavaScript runs on the Boa interpreter. Many sites still look different from " +
                    "Chrome; the project website tracks how close each one is."
            )
            .setPositiveButton("Done", null)
            .setNeutralButton("Open website") { _, _ -> openLink(WEBSITE) }
            .show()
    }

    private fun showLicences() {
        val text = listOf(
            "Geist font" to "SIL Open Font License 1.1",
            "Arimo font" to "SIL Open Font License 1.1",
            "Boa (JavaScript)" to "Unlicense or MIT",
            "tiny-skia (rasterizing)" to "BSD-3-Clause",
            "taffy (CSS grid)" to "MIT",
            "fontdue (glyphs)" to "MIT, Apache-2.0 or Zlib",
            "rustybuzz (text shaping)" to "MIT",
            "image (image decoding)" to "MIT or Apache-2.0",
            "ureq (HTTP)" to "MIT or Apache-2.0",
            "rustls, ring (TLS)" to "Apache-2.0, ISC, MIT",
            "AndroidX, Material Components" to "Apache-2.0"
        ).joinToString("\n\n") { (name, lic) -> "$name\n$lic" }
        AlertDialog.Builder(this)
            .setTitle("Open-source licences")
            .setMessage(text + "\n\nThe full list is in the NOTICE file of the source repository.")
            .setPositiveButton("Done", null)
            .show()
    }

    private fun openLink(url: String) {
        openUrl = url
        finishWithResult()
    }

    // ---- close ----------------------------------------------------------------------------

    private fun finishWithResult() {
        val data = Intent().apply {
            putExtra(EXTRA_CLEAR_COOKIES, clearCookiesRequested)
            putExtra(EXTRA_CLEAR_STORAGE, clearStorageRequested)
            putExtra(EXTRA_CLEAR_CACHE, clearCacheRequested)
            addedAdRule?.let { putExtra(EXTRA_NEW_AD_RULE, it) }
            openUrl?.let { putExtra(EXTRA_OPEN_URL, it) }
        }
        setResult(Activity.RESULT_OK, data)
        finish()
    }

    override fun finish() {
        super.finish()
        if (Build.VERSION.SDK_INT < 34) {
            @Suppress("DEPRECATION")
            overridePendingTransition(R.anim.settings_hold, R.anim.settings_close)
        }
    }
}
