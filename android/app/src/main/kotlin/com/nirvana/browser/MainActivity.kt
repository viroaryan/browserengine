package com.nirvana.browser

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.text.Editable
import android.text.TextWatcher
import android.util.TypedValue
import android.view.Gravity
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.app.ActivityOptionsCompat
import androidx.core.view.ViewCompat
import androidx.core.graphics.ColorUtils
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import com.nirvana.browser.data.BrowserPrefs
import com.nirvana.browser.data.BrowserStorage
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.data.HistoryStep
import com.nirvana.browser.data.NavigationPolicy
import com.nirvana.browser.data.OmniboxRouter
import com.nirvana.browser.data.SearchEngine
import com.nirvana.browser.data.ShortcutItem
import com.nirvana.browser.data.SmartSearchService
import com.nirvana.browser.engine.HistoryIndex
import com.nirvana.browser.engine.JsDialogs
import com.nirvana.browser.engine.NirvanaEngine
import com.nirvana.browser.engine.NirvanaView
import com.nirvana.browser.notify.SiteRequestPresenter
import com.nirvana.browser.ui.chrome.DrawableFactory
import com.nirvana.browser.ui.chrome.ToolbarScrollBehavior
import com.nirvana.browser.ui.home.HomeController
import com.nirvana.browser.ui.pages.ErrorPageCopy
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.TextRole
import com.nirvana.browser.ui.theme.Type
import com.nirvana.browser.ui.sheets.BrowserListsSheet
import com.nirvana.browser.ui.sheets.OverflowMenuSheet
import com.nirvana.browser.ui.sheets.PageDialogs
import com.nirvana.browser.ui.tabs.TabSwitcherSheet
import com.nirvana.browser.ui.tabs.TabThumbnailStore
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.BrowserTheme
import java.net.URLEncoder
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong
import androidx.core.net.toUri
import androidx.core.view.isVisible

/**
 * The browser window: address bar, start page, page view drawn by the Nirvana engine, bottom bar.
 *
 * Tabs, private tabs, address suggestions, bookmarks, history, find in page, reader view,
 * desktop site, dark web pages and settings all hang off this activity.
 */
class MainActivity : AppCompatActivity() {

    private lateinit var prefs: BrowserPrefs
    private lateinit var storage: BrowserStorage

    // Top Bar & Find Bar
    private lateinit var rootLayout: LinearLayout
    private lateinit var toolbarLayout: LinearLayout
    private lateinit var omniboxContainer: LinearLayout
    private lateinit var btnOmniboxBadge: View
    private lateinit var ivEngineBadge: ImageView
    private lateinit var ivSecurityLock: ImageView
    private lateinit var etUrl: EditText
    private lateinit var btnClearUrl: ImageView
    private lateinit var layoutShield: FrameLayout
    private lateinit var ivShield: ImageView
    private lateinit var tvBlockedBadge: TextView
    private lateinit var btnTabs: FrameLayout
    private lateinit var tvTabCount: TextView
    private lateinit var btnMenu: ImageButton
    private lateinit var progressBar: com.nirvana.browser.ui.chrome.LoadProgressBar
    private lateinit var topDivider: View

    private lateinit var findInPageBar: LinearLayout
    private lateinit var etFindQuery: EditText
    private lateinit var tvFindCount: TextView
    private lateinit var btnFindPrev: ImageButton
    private lateinit var btnFindNext: ImageButton
    private lateinit var btnFindClose: ImageButton

    // Viewports & Overlays
    private lateinit var nirvanaView: NirvanaView
    private lateinit var siteRequests: SiteRequestPresenter
    private lateinit var inlineVideos: com.nirvana.browser.ui.media.InlineVideoLayer
    private lateinit var homeContainer: FrameLayout
    private lateinit var homeLayout: ScrollView
    private lateinit var homeBackdrop: com.nirvana.browser.ui.AuroraBackdropView
    private lateinit var homeEmblemHalo: FrameLayout
    private lateinit var tvHomeGreeting: TextView
    private lateinit var recentSection: LinearLayout
    private lateinit var btnHomePrivateToggle: LinearLayout
    private lateinit var ivPrivateToggleIcon: ImageView
    private lateinit var tvPrivateToggleLabel: TextView
    private lateinit var tvHomeBrand: TextView
    private lateinit var tvHomeSubtitle: TextView
    private lateinit var homeSearchCard: LinearLayout
    private lateinit var tvHomeSearchPlaceholder: TextView
    private lateinit var ivHomeSearchIcon: ImageView
    private lateinit var btnHomeEngine: View
    private lateinit var ivHomeSearchGlyph: ImageView
    private lateinit var ivHomeEmblem: ImageView
    private lateinit var shortcutsSection: LinearLayout
    private lateinit var shortcutsGridContainer: LinearLayout
    private lateinit var cardShieldStatus: LinearLayout
    private lateinit var ivHomeShieldIcon: ImageView
    private lateinit var tvHomeShieldTitle: TextView
    private lateinit var tvHomeShieldSub: TextView
    private lateinit var shieldIconWell: View
    private lateinit var ivHomeShieldChevron: ImageView
    private lateinit var suggestionsScroll: ScrollView
    private lateinit var suggestionsPanel: LinearLayout

    // Bottom Navigation Bar
    private lateinit var bottomNavBar: LinearLayout
    private lateinit var bottomDivider: View
    private lateinit var btnBack: ImageButton
    private lateinit var btnForward: ImageButton
    private lateinit var btnHome: ImageButton
    private lateinit var btnBookmark: ImageButton
    private lateinit var btnRefresh: ImageButton

    // Browser State
    private val tabs = mutableListOf<BrowserTab>()
    private var activeTabIndex = 0
    private var nextTabId = 1L
    private var findMatchIndex = 0
    private var lastFindTotal = 0

    private val navGeneration = AtomicLong(0L)
    @Volatile
    private var isLoading = false

    private val suggestExecutor = Executors.newSingleThreadExecutor()
    private val navExecutor = Executors.newCachedThreadPool()
    private var suggestGen = 0L
    private lateinit var toolbarScrollBehavior: ToolbarScrollBehavior

    /** Bytes waiting for the user to pick where "Save as PDF" writes them. */
    private var pendingPdf: ByteArray? = null

    private val savePdfLauncher = registerForActivityResult(
        ActivityResultContracts.CreateDocument("application/pdf")
    ) { uri ->
        val bytes = pendingPdf
        pendingPdf = null
        if (uri == null || bytes == null) return@registerForActivityResult
        val saved = runCatching {
            contentResolver.openOutputStream(uri)?.use { it.write(bytes) } != null
        }.getOrDefault(false)
        notice(if (saved) "PDF saved" else "Couldn't save the PDF")
    }

    private companion object {
        /** The largest file a page's file input takes. */
        const val MAX_UPLOAD_BYTES = 100L * 1024 * 1024

        /** How long a search check's own script may run before the app judges its page. */
        const val SEARCH_CHECK_WAIT_MS = 3000L
    }

    // The page's file inputs: one document, or several for `multiple`.
    private val pickFileLauncher = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        deliverPickedFiles(listOfNotNull(uri))
    }
    private val pickFilesLauncher = registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        deliverPickedFiles(uris)
    }

    /** The toolbar's and bottom bar's visibility before page fullscreen hid them. */
    private var barsBeforeFullscreen: Pair<Int, Int>? = null

    /** Hides (or brings back) the toolbar, bottom bar and system bars for page fullscreen. */
    private fun setPageFullscreen(on: Boolean) {
        val insets = WindowInsetsControllerCompat(window, window.decorView)
        if (on) {
            if (barsBeforeFullscreen == null) barsBeforeFullscreen = toolbarLayout.visibility to bottomNavBar.visibility
            toolbarLayout.visibility = View.GONE
            bottomNavBar.visibility = View.GONE
            insets.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            insets.hide(androidx.core.view.WindowInsetsCompat.Type.systemBars())
        } else {
            val (top, bottom) = barsBeforeFullscreen ?: (View.VISIBLE to bottomNavBar.visibility)
            barsBeforeFullscreen = null
            toolbarLayout.visibility = top
            bottomNavBar.visibility = bottom
            insets.show(androidx.core.view.WindowInsetsCompat.Type.systemBars())
            lockPageOrientation("")
        }
    }

    /** `screen.orientation.lock()` from a fullscreen page ("" unlocks). */
    private fun lockPageOrientation(type: String) {
        requestedOrientation = when (type) {
            "landscape" -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            "landscape-primary" -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
            "landscape-secondary" -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_REVERSE_LANDSCAPE
            "portrait" -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
            "portrait-primary", "natural" -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
            "portrait-secondary" -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_REVERSE_PORTRAIT
            "any" -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_FULL_SENSOR
            else -> android.content.pm.ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        }
    }

    /** Opens the system file picker for a page's file input (request JSON from the engine). */
    private fun openFileChooser(json: String) {
        val req = runCatching { org.json.JSONObject(json) }.getOrNull()
        val accept = req?.optJSONArray("accept")
        val mimes = buildList {
            for (i in 0 until (accept?.length() ?: 0)) {
                val token = accept!!.optString(i)
                if (token.contains('/')) {
                    add(token)
                } else {
                    android.webkit.MimeTypeMap.getSingleton()
                        .getMimeTypeFromExtension(token.removePrefix(".").lowercase())?.let { add(it) }
                }
            }
        }.distinct().ifEmpty { listOf("*/*") }.toTypedArray()
        try {
            if (req?.optBoolean("multiple") == true) pickFilesLauncher.launch(mimes) else pickFileLauncher.launch(mimes)
        } catch (_: android.content.ActivityNotFoundException) {
            nirvanaView.deliverChosenFiles(null)
        }
    }

    /** Reads the picked documents off the main thread and hands them to the page. */
    private fun deliverPickedFiles(uris: List<Uri>) {
        if (uris.isEmpty()) {
            nirvanaView.deliverChosenFiles(null)
            return
        }
        val view = nirvanaView
        Thread {
            val files = uris.mapNotNull { readPickedFile(it) }
            view.post { view.deliverChosenFiles(files) }
        }.start()
    }

    private fun readPickedFile(uri: Uri): com.nirvana.browser.engine.NirvanaView.ChosenFile? = runCatching {
        var name = uri.lastPathSegment ?: "file"
        var size = -1L
        var modified = System.currentTimeMillis().toDouble()
        contentResolver.query(uri, null, null, null, null)?.use { c ->
            if (c.moveToFirst()) {
                val n = c.getColumnIndex(android.provider.OpenableColumns.DISPLAY_NAME)
                if (n >= 0 && !c.isNull(n)) name = c.getString(n)
                val s = c.getColumnIndex(android.provider.OpenableColumns.SIZE)
                if (s >= 0 && !c.isNull(s)) size = c.getLong(s)
                val m = c.getColumnIndex(android.provider.DocumentsContract.Document.COLUMN_LAST_MODIFIED)
                if (m >= 0 && !c.isNull(m)) modified = c.getLong(m).toDouble()
            }
        }
        // Pages get files up to 100 MB each.
        if (size > MAX_UPLOAD_BYTES) return@runCatching null
        val bytes = contentResolver.openInputStream(uri)?.use { it.readBytes() } ?: return@runCatching null
        if (bytes.size > MAX_UPLOAD_BYTES) return@runCatching null
        val mime = contentResolver.getType(uri) ?: "application/octet-stream"
        com.nirvana.browser.engine.NirvanaView.ChosenFile(name, mime, modified, bytes)
    }.getOrNull()

    private val settingsLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        applyPrefsToUiAndEngine()
        if (result.resultCode == Activity.RESULT_OK && result.data != null) {
            val d = result.data!!
            if (d.getBooleanExtra(SettingsActivity.EXTRA_CLEAR_COOKIES, false)) {
                forEachTabEngine { it.clearCookies() }
            }
            if (d.getBooleanExtra(SettingsActivity.EXTRA_CLEAR_STORAGE, false)) {
                forEachTabEngine { it.clearStorage() }
            }
            if (d.getBooleanExtra(SettingsActivity.EXTRA_CLEAR_CACHE, false)) {
                forEachTabEngine { it.clearImageCache() }
            }
            d.getStringExtra(SettingsActivity.EXTRA_NEW_AD_RULE)?.let { rule ->
                forEachTabEngine { it.addAdBlockRule(rule) }
            }
            d.getStringExtra(SettingsActivity.EXTRA_OPEN_URL)?.let { url -> navigateTo(url) }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        BrowserTheme.applyAccentTheme(this)
        setContentView(R.layout.activity_main)

        rootLayout = findViewById(R.id.rootLayout)
        val minTop = (34 * resources.displayMetrics.density).toInt()
        ViewCompat.setOnApplyWindowInsetsListener(rootLayout) { view, windowInsets ->
            val insets = windowInsets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            )
            view.setPadding(insets.left, insets.top.coerceAtLeast(minTop), insets.right, insets.bottom)
            windowInsets
        }

        prefs = BrowserPrefs(this)
        storage = BrowserStorage(this)
        if (!HistoryIndex.isSeeded) {
            val seedStorage = storage
            suggestExecutor.submit { seedStorage.syncHistoryIndex() }
        }

        initViews()
        setupListeners()
        setupBackDispatcher()
        initFirstTab()
        applyPrefsToUiAndEngine()
        applyWideLayout(resources.configuration.screenWidthDp)
        if (currentTab().isOnHome) {
            renderRecentPages()
            animateHomeIn()
        }
        // Once after an update that changes the look: what's new, so it isn't missed.
        if (savedInstanceState == null && com.nirvana.browser.ui.sheets.WhatsNewSheet.shouldShow(this)) {
            rootLayout.postDelayed({
                if (!isFinishing && !isDestroyed) {
                    com.nirvana.browser.ui.sheets.WhatsNewSheet.show(this, currentPalette())
                }
            }, 700)
        }
        if (!siteRequests.onNotificationIntent(intent)) handleIncomingIntent(intent)
    }

    override fun onNewIntent(intent: Intent?) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (::siteRequests.isInitialized && siteRequests.onNotificationIntent(intent)) return
        intent?.let { handleIncomingIntent(it) }
    }

    override fun onDestroy() {
        JsDialogs.detach(this)
        navGeneration.incrementAndGet()
        suggestExecutor.shutdownNow()
        navExecutor.shutdownNow()
        if (::nirvanaView.isInitialized) {
            nirvanaView.destroyEngine()
        }
        super.onDestroy()
    }

    private fun setupBackDispatcher() {
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                // Back first leaves a page's fullscreen video or element.
                if (nirvanaView.pageFullscreen && nirvanaView.exitPageFullscreen()) return
                if (findInPageBar.isVisible) {
                    findInPageBar.visibility = View.GONE
                    etFindQuery.setText("")
                    return
                }
                if (suggestionsScroll.isVisible) {
                    suggestionsScroll.visibility = View.GONE
                    etUrl.clearFocus()
                    return
                }
                val tab = currentTab()
                if (tab.backStack.isNotEmpty() || !tab.isOnHome) {
                    navigateBack()
                } else {
                    isEnabled = false
                    onBackPressedDispatcher.onBackPressed()
                    isEnabled = true
                }
            }
        })
    }

    private fun initViews() {
        toolbarLayout = findViewById(R.id.toolbarLayout)
        omniboxContainer = findViewById(R.id.omniboxContainer)
        btnOmniboxBadge = findViewById(R.id.btnOmniboxBadge)
        ivEngineBadge = findViewById(R.id.ivEngineBadge)
        ivSecurityLock = findViewById(R.id.ivSecurityLock)
        etUrl = findViewById(R.id.etUrl)
        btnClearUrl = findViewById(R.id.btnClearUrl)
        layoutShield = findViewById(R.id.layoutShield)
        ivShield = findViewById(R.id.ivShield)
        tvBlockedBadge = findViewById(R.id.tvBlockedBadge)
        btnTabs = findViewById(R.id.btnTabs)
        tvTabCount = findViewById(R.id.tvTabCount)
        btnMenu = findViewById(R.id.btnMenu)
        progressBar = findViewById(R.id.progressBar)
        topDivider = findViewById(R.id.topDivider)

        findInPageBar = findViewById(R.id.findInPageBar)
        etFindQuery = findViewById(R.id.etFindQuery)
        tvFindCount = findViewById(R.id.tvFindCount)
        btnFindPrev = findViewById(R.id.btnFindPrev)
        btnFindNext = findViewById(R.id.btnFindNext)
        btnFindClose = findViewById(R.id.btnFindClose)

        nirvanaView = findViewById(R.id.nirvanaView)
        homeContainer = findViewById(R.id.homeContainer)
        homeLayout = findViewById(R.id.homeLayout)
        homeBackdrop = findViewById(R.id.homeBackdrop)
        homeEmblemHalo = findViewById(R.id.homeEmblemHalo)
        tvHomeGreeting = findViewById(R.id.tvHomeGreeting)
        recentSection = findViewById(R.id.recentSection)
        btnHomePrivateToggle = findViewById(R.id.btnHomePrivateToggle)
        ivPrivateToggleIcon = findViewById(R.id.ivPrivateToggleIcon)
        tvPrivateToggleLabel = findViewById(R.id.tvPrivateToggleLabel)
        tvHomeBrand = findViewById(R.id.tvHomeBrand)
        tvHomeSubtitle = findViewById(R.id.tvHomeSubtitle)
        homeSearchCard = findViewById(R.id.homeSearchCard)
        ivHomeSearchIcon = findViewById(R.id.ivHomeSearchIcon)
        tvHomeSearchPlaceholder = findViewById(R.id.tvHomeSearchPlaceholder)
        btnHomeEngine = findViewById(R.id.btnHomeEngine)
        ivHomeSearchGlyph = findViewById(R.id.ivHomeSearchGlyph)
        ivHomeEmblem = findViewById(R.id.ivHomeEmblem)
        shortcutsSection = findViewById(R.id.shortcutsSection)
        shortcutsGridContainer = findViewById(R.id.shortcutsGridContainer)
        cardShieldStatus = findViewById(R.id.cardShieldStatus)
        ivHomeShieldIcon = findViewById(R.id.ivHomeShieldIcon)
        tvHomeShieldTitle = findViewById(R.id.tvHomeShieldTitle)
        tvHomeShieldSub = findViewById(R.id.tvHomeShieldSub)
        shieldIconWell = findViewById(R.id.shieldIconWell)
        ivHomeShieldChevron = findViewById(R.id.ivHomeShieldChevron)
        suggestionsScroll = findViewById(R.id.suggestionsScroll)
        suggestionsPanel = findViewById(R.id.suggestionsPanel)

        bottomNavBar = findViewById(R.id.bottomNavBar)
        bottomDivider = findViewById(R.id.bottomDivider)
        btnBack = findViewById(R.id.btnBack)
        btnForward = findViewById(R.id.btnForward)
        btnHome = findViewById(R.id.btnHome)
        btnBookmark = findViewById(R.id.btnBookmark)
        btnRefresh = findViewById(R.id.btnRefresh)

        // Bar buttons dip slightly when pressed, so each tap is felt.
        for (b in listOf<View>(btnBack, btnForward, btnHome, btnBookmark, btnRefresh, btnTabs, btnMenu, layoutShield)) {
            Ui.pressScale(b, 0.86f)
        }
        Ui.pressScale(homeSearchCard, 0.98f)
        Ui.pressScale(cardShieldStatus, 0.98f)
        Type.apply(tvHomeBrand, TextRole.DISPLAY)
        Type.apply(tvHomeGreeting, TextRole.LABEL)
        tvHomeGreeting.letterSpacing = 0.04f
        Type.apply(tvHomeSubtitle, TextRole.SUPPORTING)
        Type.apply(tvHomeSearchPlaceholder, TextRole.BODY)
        Type.apply(tvHomeShieldTitle, TextRole.BODY_STRONG)
        Type.apply(tvHomeShieldSub, TextRole.SUPPORTING)
        Type.apply(tvPrivateToggleLabel, TextRole.LABEL)
        Type.apply(tvTabCount, TextRole.MICRO)
        Type.apply(tvBlockedBadge, TextRole.MICRO)
        Type.apply(tvFindCount, TextRole.SUPPORTING)
        etUrl.typeface = Type.face(this, 400)
        etFindQuery.typeface = Type.face(this, 400)

        com.nirvana.browser.ui.chrome.BarSwipeTabs.attach(bottomNavBar) { dir -> swipeToNeighbourTab(dir) }
        toolbarScrollBehavior = ToolbarScrollBehavior(this, bottomNavBar)
        toolbarScrollBehavior.allowBottomBar = prefs.showBottomBar
        nirvanaView.onScrollDeltaListener = { dy ->
            toolbarScrollBehavior.onScrollDelta(dy)
            backToTop.onScrollDelta(dy)
        }
        siteRequests = SiteRequestPresenter(this) { block -> nirvanaView.runOnEngine(block) }
        nirvanaView.onSiteRequestsListener = { tabId, json -> siteRequests.handle(tabId, json) }
        // Muted autoplay videos play in place, on a layer just above the page.
        inlineVideos = com.nirvana.browser.ui.media.InlineVideoLayer(
            this,
            surfaceToView = { nirvanaView.surfaceToViewScale },
            runScript = { script -> nirvanaView.runScript(script) },
            pageUrl = { nirvanaView.videoLayersPageUrl },
            cookieHeader = { url -> nirvanaView.cookieHeader(url) },
        )
        (nirvanaView.parent as? android.view.ViewGroup)?.let { parent ->
            parent.addView(inlineVideos, parent.indexOfChild(nirvanaView) + 1, nirvanaView.layoutParams)
        }
        nirvanaView.onVideoLayersListener = { json ->
            inlineVideos.visibility = nirvanaView.visibility
            inlineVideos.update(json)
        }
        // Players move with the page on every scrolled frame, not only on the next list.
        nirvanaView.onPageScrolledListener = { sx, sy ->
            inlineVideos.onPageScrolled(sx, sy)
            backToTop.onPageScrolled(sy, nirvanaView.height / resources.displayMetrics.density)
        }
        setupPullToRefresh()
    }

    private lateinit var pullIndicator: FrameLayout
    private lateinit var pullIcon: ImageView

    /**
     * Pull down at the top of a page to reload it: a round refresh badge follows the finger
     * and turns, fills with the accent once far enough, and spins while the page reloads.
     */
    private fun setupPullToRefresh() {
        val size = Ui.dp(this, 44)
        pullIcon = ImageView(this).apply {
            setImageResource(R.drawable.ic_refresh)
            layoutParams = FrameLayout.LayoutParams(Ui.dp(this@MainActivity, 22), Ui.dp(this@MainActivity, 22), Gravity.CENTER)
        }
        pullIndicator = FrameLayout(this).apply {
            elevation = Ui.dp(this@MainActivity, 6).toFloat()
            alpha = 0f
            visibility = View.GONE
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            addView(pullIcon)
        }
        (nirvanaView.parent as? android.view.ViewGroup)?.addView(
            pullIndicator,
            FrameLayout.LayoutParams(size, size, Gravity.TOP or Gravity.CENTER_HORIZONTAL)
        )
        val threshold = Ui.dp(this, 72).toFloat()
        nirvanaView.onPullListener = { distance, done ->
            val pal = currentPalette()
            val armed = distance >= threshold
            pullIndicator.background = Ui.oval(if (armed) pal.accentColor else pal.surfaceBg)
            Ui.tintShadow(pullIndicator, pal)
            pullIcon.setColorFilter(if (armed) pal.onAccent else pal.accentColor)
            if (!done) {
                pullIndicator.animate().cancel()
                pullIcon.animate().cancel()
                pullIndicator.visibility = View.VISIBLE
                val f = (distance / threshold).coerceIn(0f, 1.4f)
                pullIndicator.alpha = f.coerceAtMost(1f)
                pullIndicator.translationY = distance.coerceAtMost(threshold * 1.4f) - size / 2f
                pullIndicator.scaleX = 0.6f + 0.4f * f.coerceAtMost(1f)
                pullIndicator.scaleY = pullIndicator.scaleX
                pullIcon.rotation = distance * 1.6f
                if (armed && pullIndicator.tag != true) {
                    pullIndicator.tag = true
                    pullIndicator.performHapticFeedback(android.view.HapticFeedbackConstants.VIRTUAL_KEY)
                } else if (!armed) {
                    pullIndicator.tag = false
                }
            } else if (armed && !currentTab().isOnHome) {
                pullIndicator.tag = false
                pullIndicator.animate().translationY(threshold * 0.8f).scaleX(1f).scaleY(1f).setDuration(160).start()
                pullIcon.animate().rotationBy(720f).setDuration(900)
                    .setInterpolator(android.view.animation.AccelerateDecelerateInterpolator()).withEndAction {
                        pullIndicator.animate().alpha(0f).scaleX(0.6f).scaleY(0.6f).setDuration(200)
                            .withEndAction { pullIndicator.visibility = View.GONE }.start()
                    }.start()
                reloadCurrentTab()
            } else {
                pullIndicator.tag = false
                pullIndicator.animate().translationY(-size.toFloat()).alpha(0f).setDuration(180)
                    .withEndAction { pullIndicator.visibility = View.GONE }.start()
            }
        }
    }

    private fun initFirstTab() {
        tabs.clear()
        val nativeId = nirvanaView.ensureSessionTab()
        tabs.add(
            BrowserTab(
                id = nextTabId++,
                title = "Home",
                isOnHome = true,
                nativeId = nativeId,
                desktopMode = prefs.desktopModeDefault
            )
        )
        activeTabIndex = 0
        updateTabUiState()
    }

    private fun currentTab(): BrowserTab = tabs[activeTabIndex.coerceIn(0, tabs.lastIndex)]

    /** Applies the persisted per-tab engine preferences to one tab engine. */
    private fun configureTabEngine(engine: NirvanaEngine, tab: BrowserTab) {
        engine.setAdBlockEnabled(prefs.adBlockEnabled)
        for (rule in prefs.getCustomAdRules()) {
            engine.addAdBlockRule(rule)
        }
        engine.configure(
            desktopMode = tab.desktopMode,
            httpsOnly = prefs.httpsOnly,
            jsEnabled = prefs.jsEnabled,
            forceDark = prefs.forceDarkWeb,
            doNotTrack = prefs.doNotTrack
        )
        // Pages see the phone's theme through prefers-color-scheme, as in Chrome. The system
        // configuration, not this activity's: the app's own light/dark theme setting
        // overrides the activity's uiMode.
        val night = android.content.res.Resources.getSystem().configuration.uiMode and
            android.content.res.Configuration.UI_MODE_NIGHT_MASK
        engine.setPrefersDark(night == android.content.res.Configuration.UI_MODE_NIGHT_YES)
    }

    /** Runs [action] against every open tab engine, closing the temporary handles. */
    private fun forEachTabEngine(action: (NirvanaEngine) -> Unit) {
        for (tab in tabs) {
            if (tab.nativeId == 0L) continue
            val tabEngine = nirvanaView.engineForTab(tab.nativeId)
            action(tabEngine)
            tabEngine.close()
        }
        if (tabs.isEmpty()) action(nirvanaView.engine)
    }

    private fun applyPrefsToUiAndEngine() {
        nirvanaView.userZoomFactor = prefs.textZoomPercent / 100f
        // Apply privacy/toggle preferences to every tab engine, not only the visible one.
        for (tab in tabs) {
            if (tab.nativeId == 0L) continue
            val tabEngine = nirvanaView.engineForTab(tab.nativeId)
            configureTabEngine(tabEngine, tab)
            tabEngine.close()
        }
        if (tabs.isEmpty()) {
            configureTabEngine(nirvanaView.engine, BrowserTab(id = nextTabId++))
        }
        val tab = currentTab()
        shortcutsSection.visibility = if (prefs.showShortcuts) View.VISIBLE else View.GONE
        toolbarScrollBehavior.allowBottomBar = prefs.showBottomBar

        applyThemeStyling()
        updateEnginePillsUi()
        updateSearchHints()
        rebuildHomeShortcutsGrid()
        updateShieldBadge()
        if (!tab.isOnHome) {
            nirvanaView.requestRender()
        }
    }

    override fun onConfigurationChanged(newConfig: android.content.res.Configuration) {
        super.onConfigurationChanged(newConfig)
        // Night mode can change while the browser is open (system theme, or a theme picked in
        // Settings); restyle in place instead of recreating and losing tab state.
        if (tabs.isNotEmpty()) applyPrefsToUiAndEngine()
        applyWideLayout(newConfig.screenWidthDp)
    }

    /**
     * On tablets, foldables and in landscape the start page keeps a readable column (560dp)
     * and the floating bottom bar a thumb-sized width (520dp), centred, instead of stretching
     * across the whole screen.
     */
    private fun applyWideLayout(screenWidthDp: Int) {
        val column = homeLayout.getChildAt(0) ?: return
        val side = ((screenWidthDp - 560) / 2).coerceAtLeast(20)
        column.setPadding(Ui.dp(this, side), column.paddingTop, Ui.dp(this, side), column.paddingBottom)
        (bottomNavBar.layoutParams as? FrameLayout.LayoutParams)?.let { lp ->
            lp.width = if (screenWidthDp > 560) Ui.dp(this, 520) else android.view.ViewGroup.LayoutParams.MATCH_PARENT
            lp.gravity = Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL
            bottomNavBar.layoutParams = lp
        }
    }

    override fun onResume() {
        super.onResume()
        BrowserTheme.applyAccentTheme(this)
        JsDialogs.attach(this)
        if (tabs.isNotEmpty()) {
            applyThemeStyling()
            updateEnginePillsUi()
            rebuildHomeShortcutsGrid()
        }
    }

    private fun currentPalette(): BrowserPalette =
        BrowserTheme.resolveForContext(this, prefs.appTheme, currentTab().isIncognito)

    private fun captureCurrentTabThumbnail() {
        val tab = tabs.getOrNull(activeTabIndex) ?: return
        if (!tab.isOnHome) {
            TabThumbnailStore.put(tab.id, nirvanaView.captureThumbnail())
        }
    }

    private fun applyThemeStyling() {
        val tab = currentTab()
        val pal = currentPalette()
        backToTop.setPalette(pal)
        backToTop.setBottomMargin(if (prefs.showBottomBar) 88 else 24)
        backToTop.enabled = !tab.isOnHome
        val barColor = pal.barBg
        val primaryText = pal.primaryText
        val secondaryText = pal.secondaryText
        val r = { v: Int -> Ui.dp(this, v).toFloat() }

        val insets = WindowInsetsControllerCompat(window, window.decorView)
        insets.isAppearanceLightStatusBars = !pal.isDark
        insets.isAppearanceLightNavigationBars = !pal.isDark
        Ui.setSystemBarColors(window, status = barColor, navigation = barColor)

        rootLayout.setBackgroundColor(barColor)
        toolbarLayout.setBackgroundColor(barColor)
        homeContainer.setBackgroundColor(pal.backdropBase)
        homeBackdrop.setPalette(pal)
        topDivider.setBackgroundColor(pal.borderColor)
        // The start page's glow runs up to the toolbar; a line there would cut it off.
        topDivider.visibility = if (tab.isOnHome) View.INVISIBLE else View.VISIBLE
        bottomDivider.setBackgroundColor(pal.borderColor)

        // Floating bottom bar: a rounded surface capsule with a hairline edge and a soft
        // shadow, hovering over the page instead of a flat strip across the screen.
        bottomNavBar.background = Ui.rounded(
            ColorUtils.setAlphaComponent(pal.surfaceBg, if (pal.isDark) 0xF5 else 0xFA),
            r(29),
            pal.borderColor,
            maxOf(1, Ui.dp(this, 0.7f))
        )
        Ui.tintShadow(bottomNavBar, pal)

        styleOmnibox(pal, etUrl.hasFocus())
        btnOmniboxBadge.background = Ui.ripple(pal, null, r(19))
        btnClearUrl.background = Ui.ripple(pal, null, r(17))
        layoutShield.foreground = Ui.ripple(pal, null, r(21))
        btnTabs.foreground = Ui.ripple(pal, null, r(21))
        btnMenu.background = Ui.ripple(pal, null, r(21))

        homeSearchCard.background = Ui.ripple(
            pal,
            Ui.rounded(pal.surfaceBg, r(30), pal.borderColor, maxOf(1, Ui.dp(this, 0.7f))),
            r(30)
        )
        Ui.tintShadow(homeSearchCard, pal)
        homeEmblemHalo.background = Ui.halo(
            ColorUtils.setAlphaComponent(pal.accentColor, if (pal.isDark) 0x55 else 0x38),
            r(48)
        )
        btnHomeEngine.background = Ui.ripple(pal, null, r(21))
        suggestionsScroll.background = Ui.rounded(pal.surfaceBg, r(24), pal.borderColor, maxOf(1, Ui.dp(this, 0.7f)))
        suggestionsScroll.clipToOutline = true
        Ui.tintShadow(suggestionsScroll, pal)
        cardShieldStatus.background = Ui.ripple(
            pal,
            Ui.rounded(pal.surfaceBg, r(22), pal.borderColor, maxOf(1, Ui.dp(this, 0.7f))),
            r(22)
        )
        Ui.tintShadow(cardShieldStatus, pal)
        shieldIconWell.background = Ui.oval(pal.shieldSoftBg)
        btnHomePrivateToggle.background = Ui.ripple(
            pal,
            Ui.rounded(if (tab.isIncognito) pal.accentSoftBg else pal.controlBg, r(18)),
            r(18)
        )
        tvBlockedBadge.background = Ui.rounded(pal.accentColor, r(8))
        tvBlockedBadge.setTextColor(pal.onAccent)

        // Find bar: the query in its own rounded field, the match count in an accent chip.
        findInPageBar.setBackgroundColor(barColor)
        etFindQuery.background = Ui.rounded(pal.controlBg, r(20))
        etFindQuery.setPadding(Ui.dp(this, 16), 0, Ui.dp(this, 12), 0)
        (etFindQuery.layoutParams as? android.view.ViewGroup.MarginLayoutParams)?.let {
            it.topMargin = Ui.dp(this, 7)
            it.bottomMargin = Ui.dp(this, 7)
            it.marginEnd = Ui.dp(this, 8)
            etFindQuery.layoutParams = it
        }
        tvFindCount.background = Ui.rounded(pal.accentSoftBg, r(11))
        tvFindCount.setPadding(Ui.dp(this, 9), Ui.dp(this, 3), Ui.dp(this, 9), Ui.dp(this, 3))
        etFindQuery.setTextColor(primaryText)
        etFindQuery.setHintTextColor(secondaryText)
        tvFindCount.setTextColor(pal.accentColor)
        btnFindPrev.setColorFilter(primaryText)
        btnFindNext.setColorFilter(primaryText)
        btnFindClose.setColorFilter(primaryText)

        etUrl.setTextColor(primaryText)
        etUrl.setHintTextColor(secondaryText)
        etUrl.highlightColor = pal.accentSoftBg
        // The tab counter: an outlined rounded square, in the accent inside a private tab.
        val countInk = if (tab.isIncognito) pal.accentColor else primaryText
        tvTabCount.setTextColor(countInk)
        tvTabCount.background = Ui.rounded(
            if (tab.isIncognito) pal.accentSoftBg else 0, r(7), countInk, Ui.dp(this, 1.6f)
        )

        tvHomeBrand.setTextColor(primaryText)
        tvHomeBrand.text = if (tab.isIncognito) "Private tab" else "Nirvana"
        paintWordmark(pal)
        tvHomeGreeting.setTextColor(secondaryText)
        tvHomeGreeting.text = getString(
            if (tab.isIncognito) R.string.greeting_private
            else HomeController.greetingRes(java.util.Calendar.getInstance().get(java.util.Calendar.HOUR_OF_DAY))
        )
        tvHomeSubtitle.text = if (tab.isIncognito) {
            "History, cookies and site data from this tab are forgotten when you close it"
        } else {
            "A browser engine built from scratch"
        }
        tvHomeSubtitle.gravity = Gravity.CENTER
        tvHomeSubtitle.setTextColor(secondaryText)
        ivHomeEmblem.setImageResource(if (tab.isIncognito) R.drawable.ic_incognito else R.drawable.ic_nirvana_emblem)
        if (tab.isIncognito) ivHomeEmblem.setColorFilter(pal.accentColor) else ivHomeEmblem.clearColorFilter()
        tvHomeSearchPlaceholder.setTextColor(secondaryText)
        ivHomeSearchGlyph.setColorFilter(secondaryText)

        tvPrivateToggleLabel.text = if (tab.isIncognito) "Leave private" else "Private"
        val toggleInk = if (tab.isIncognito) pal.accentColor else primaryText
        tvPrivateToggleLabel.setTextColor(toggleInk)
        ivPrivateToggleIcon.setColorFilter(toggleInk)

        tvHomeShieldTitle.setTextColor(primaryText)
        tvHomeShieldSub.setTextColor(secondaryText)
        ivHomeShieldChevron.setColorFilter(secondaryText)

        btnBack.setColorFilter(primaryText)
        btnForward.setColorFilter(primaryText)
        // On the start page the home button shows where you are: accent ink on a soft pill.
        if (tab.isOnHome) {
            btnHome.setColorFilter(pal.accentColor)
            btnHome.background = Ui.ripple(pal, Ui.rounded(pal.accentSoftBg, r(18)).let {
                android.graphics.drawable.InsetDrawable(it, Ui.dp(this, 10), Ui.dp(this, 9), Ui.dp(this, 10), Ui.dp(this, 9))
            }, r(18))
        } else {
            btnHome.setColorFilter(primaryText)
            btnHome.background = Ui.ripple(pal, null, r(22))
        }
        btnRefresh.setColorFilter(primaryText)
        btnMenu.setColorFilter(primaryText)
        btnClearUrl.setColorFilter(secondaryText)
        btnBookmark.setColorFilter(primaryText)
        val adOn = nirvanaView.engine.isAdBlockEnabled()
        ivHomeShieldIcon.setImageResource(if (adOn) R.drawable.ic_shield else R.drawable.ic_shield_off)
        ivHomeShieldIcon.setColorFilter(if (adOn) pal.shieldColor else secondaryText)
        shieldIconWell.background = Ui.oval(if (adOn) pal.shieldSoftBg else pal.borderColor)
        ivShield.setImageResource(if (adOn) R.drawable.ic_shield else R.drawable.ic_shield_off)
        ivShield.setColorFilter(if (adOn) pal.shieldColor else secondaryText)
        progressBar.setGradient(pal.accentColor, Ui.accentEnd(pal))
    }

    /**
     * The address field's pill. While typing it gets an accent ring and lifts to the surface
     * colour, so it is obvious where the keyboard is writing.
     */
    private fun styleOmnibox(pal: BrowserPalette, focused: Boolean) {
        val r = Ui.dp(this, 23).toFloat()
        omniboxContainer.background = if (focused) {
            Ui.rounded(pal.surfaceBg, r, pal.accentColor, Ui.dp(this, 1.6f))
        } else {
            Ui.rounded(pal.omniboxBg, r)
        }
    }

    /** The start page wordmark in an indigo → violet gradient (solid text in private tabs). */
    private fun paintWordmark(pal: BrowserPalette) {
        val text = tvHomeBrand.text?.toString().orEmpty()
        if (pal.isIncognito || text.isEmpty()) {
            tvHomeBrand.paint.shader = null
            tvHomeBrand.invalidate()
            return
        }
        val w = tvHomeBrand.paint.measureText(text).coerceAtLeast(1f)
        val from = pal.accentColor
        val to = Ui.accentEnd(pal)
        tvHomeBrand.paint.shader = android.graphics.LinearGradient(
            0f, 0f, w, 0f, from, to, android.graphics.Shader.TileMode.CLAMP
        )
        tvHomeBrand.invalidate()
    }

    private fun setupListeners() {
        btnOmniboxBadge.setOnClickListener {
            if (currentTab().isOnHome) {
                showSearchEngineSheet()
            } else {
                showSiteSecurityDialog()
            }
        }

        homeSearchCard.setOnClickListener {
            omniboxContainer.visibility = View.VISIBLE
            etUrl.requestFocus()
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            imm?.showSoftInput(etUrl, 0) // the user asked for it: an explicit request
        }

        btnHomeEngine.setOnClickListener {
            showSearchEngineSheet()
        }

        btnHomePrivateToggle.setOnClickListener {
            if (currentTab().isIncognito) {
                val normalIdx = tabs.indexOfFirst { !it.isIncognito }
                if (normalIdx >= 0) {
                    closeActiveTab()
                } else {
                    createNewTab(isIncognito = false)
                }
            } else {
                createNewTab(isIncognito = true)
            }
        }

        btnTabs.setOnClickListener { showTabsSheet() }
        btnTabs.setOnLongClickListener {
            btnTabs.performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
            showTabQuickActions()
            true
        }
        btnMenu.setOnClickListener { showOverflowSheet() }
        layoutShield.setOnClickListener { showShieldDialog() }
        cardShieldStatus.setOnClickListener { showShieldDialog() }

        btnBack.setOnClickListener { navigateBack() }
        btnBack.setOnLongClickListener {
            if (currentTab().backStack.isEmpty()) return@setOnLongClickListener false
            btnBack.performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
            showBackHistorySheet()
            true
        }
        btnForward.setOnClickListener { navigateForward() }
        btnHome.setOnClickListener {
            stopLoading()
            showHomeScreen()
        }
        btnRefresh.setOnClickListener {
            if (isLoading) {
                stopLoading()
                notice("Stopped loading")
            } else {
                reloadCurrentTab()
            }
        }
        btnBookmark.setOnClickListener {
            if (currentTab().isOnHome) {
                showBookmarksSheet()
            } else {
                toggleCurrentBookmark()
            }
        }

        btnClearUrl.setOnClickListener {
            // Clearing leaves the field's empty-state panel (current page, paste, recent).
            etUrl.setText("")
            btnClearUrl.visibility = View.GONE
        }

        etUrl.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {
                btnClearUrl.visibility = if (s.isNullOrEmpty() || !etUrl.hasFocus()) View.GONE else View.VISIBLE
                if (etUrl.hasFocus()) {
                    scheduleOmniboxSuggestions(s?.toString() ?: "")
                }
            }
            override fun afterTextChanged(s: Editable?) {}
        })

        etUrl.setOnFocusChangeListener { _, hasFocus ->
            val tab = currentTab()
            styleOmnibox(currentPalette(), hasFocus)
            if (hasFocus) {
                if (!tab.isOnHome && !tab.isSearchSerp && tab.url.isNotEmpty()) {
                    etUrl.setText(tab.url)
                }
                if (etUrl.text.isNotEmpty()) etUrl.selectAll()
                btnClearUrl.visibility = if (etUrl.text.isNotEmpty()) View.VISIBLE else View.GONE
                scheduleOmniboxSuggestions(etUrl.text.toString())
            } else {
                btnClearUrl.visibility = View.GONE
                suggestionsScroll.visibility = View.GONE
                syncOmniboxVisibility()
                if (!tab.isOnHome && !tab.isSearchSerp && tab.url.isNotEmpty()) {
                    etUrl.setText(omniboxText(tab.url))
                }
            }
        }

        etUrl.setOnEditorActionListener { _, actionId, event ->
            val isEnter = event != null && event.keyCode == KeyEvent.KEYCODE_ENTER &&
                (event.action == KeyEvent.ACTION_DOWN || event.action == KeyEvent.ACTION_UP)
            val isSearchAction = actionId == EditorInfo.IME_ACTION_SEARCH ||
                actionId == EditorInfo.IME_ACTION_GO ||
                actionId == EditorInfo.IME_ACTION_DONE ||
                actionId == EditorInfo.IME_ACTION_SEND ||
                actionId == EditorInfo.IME_ACTION_UNSPECIFIED

            if (isSearchAction || isEnter) {
                submitCurrentOmnibox()
                true
            } else {
                false
            }
        }

        etUrl.setOnKeyListener { _, keyCode, event ->
            if ((keyCode == KeyEvent.KEYCODE_ENTER || keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) &&
                event.action == KeyEvent.ACTION_UP
            ) {
                submitCurrentOmnibox()
                true
            } else {
                false
            }
        }

        etFindQuery.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {
                findMatchIndex = 0
                runFindInPage()
            }
            override fun afterTextChanged(s: Editable?) {}
        })
        btnFindNext.setOnClickListener {
            if (lastFindTotal > 0) {
                findMatchIndex = (findMatchIndex + 1) % lastFindTotal
                runFindInPage()
            }
        }
        btnFindPrev.setOnClickListener {
            if (lastFindTotal > 0) {
                findMatchIndex = if (findMatchIndex == 0) lastFindTotal - 1 else findMatchIndex - 1
                runFindInPage()
            }
        }
        btnFindClose.setOnClickListener {
            findInPageBar.visibility = View.GONE
            etFindQuery.setText("")
            hideKeyboard()
        }

        nirvanaView.onLinkClickListener = { rawUrl ->
            val clean = SmartSearchService.unwrapSearchUrl(rawUrl)
            runOnUiThread {
                if (pageMayOpen(clean)) navigateTo(clean)
            }
        }
        // Call, mail, message, map, WhatsApp, UPI and intent: links open their app; an
        // intent: link whose app is missing loads its web fallback.
        nirvanaView.onAppLinkListener = { url ->
            runOnUiThread {
                if (!com.nirvana.browser.engine.AppLinks.open(this, url)) {
                    val fallback = com.nirvana.browser.engine.AppLinks.intentFallbackUrl(url)
                    if (fallback != null) navigateTo(fallback) else notice("No app on this phone can open this link")
                }
            }
        }
        nirvanaView.onFileChooserListener = { json -> runOnUiThread { openFileChooser(json) } }
        nirvanaView.onFullscreenListener = { on -> runOnUiThread { setPageFullscreen(on) } }
        // window.print() opens the same save-as-PDF sheet as the menu.
        nirvanaView.onPrintListener = { runOnUiThread { saveCurrentPageAsPdf() } }
        // A single-page app's route change (pushState, #fragment) updates the tab and the
        // address bar; nothing was loaded.
        nirvanaView.onUrlChangeListener = { url ->
            runOnUiThread {
                val tab = currentTab()
                if (!tab.isOnHome && url.isNotEmpty()) {
                    tab.url = url
                    if (!etUrl.hasFocus()) etUrl.setText(omniboxText(url))
                }
            }
        }
        // window.close() closes a tab that a page opened; other tabs stay, as in browsers.
        nirvanaView.onWindowCloseListener = {
            runOnUiThread { if (currentTab().openedByScript) closeTabAt(activeTabIndex) }
        }
        nirvanaView.onOrientationLockListener = { o -> runOnUiThread { lockPageOrientation(o) } }
        nirvanaView.onDownloadListener = { offer, bytes, cookie ->
            runOnUiThread {
                if (bytes == null) {
                    val name = com.nirvana.browser.engine.Downloads.start(this, offer, cookie) { id -> logDownload(offer, currentTab().isIncognito, managerId = id) }
                    if (name != null) notice("Downloading $name", actionLabel = if (currentTab().isIncognito) null else "View") { showDownloadsSheet() }
                    else notice("Couldn't start the download", long = true)
                } else {
                    val incognito = currentTab().isIncognito
                    Thread {
                        val name = com.nirvana.browser.engine.Downloads.save(applicationContext, offer, bytes) { uri ->
                            logDownload(offer, incognito, contentUri = uri?.toString().orEmpty(), size = bytes.size.toLong())
                        }
                        runOnUiThread {
                            if (name != null) notice("Saved $name to Downloads", actionLabel = if (incognito) null else "View") { showDownloadsSheet() }
                            else notice("Couldn't save the file", long = true)
                        }
                    }.start()
                }
            }
        }
        nirvanaView.onNewTabListener = { url ->
            runOnUiThread {
                if (pageMayOpen(url)) {
                    createNewTab(currentTab().isIncognito)
                    currentTab().openedByScript = true
                    navigateTo(url)
                }
            }
        }
        nirvanaView.onLinkLongPressListener = { url, text, image -> showLinkActions(url, text, image) }
        nirvanaView.onWebSearchListener = { text ->
            runOnUiThread {
                createNewTab(currentTab().isIncognito)
                performSearch(text)
            }
        }
        nirvanaView.onEmbedClickListener = { watchUrl, _ ->
            runOnUiThread { openEmbed(watchUrl) }
        }
        nirvanaView.onMediaClickListener = { mediaUrl, pageUrl, info ->
            val view = nirvanaView
            val page = object : com.nirvana.browser.ui.media.VideoPlayerDialog.PageBridge {
                override fun cookieHeader(url: String): String? = view.cookieHeader(url)
                override fun runScript(script: String) = view.runScript(script)
                override fun evalJs(script: String): String? = view.evaluateJs(script)
            }
            runOnUiThread {
                com.nirvana.browser.ui.media.VideoPlayerDialog.show(this, mediaUrl, pageUrl, info, page)
            }
        }
    }

    /**
     * Opens a tapped video embed: in the site's own app when one is installed (YouTube,
     * Spotify ...), otherwise as a page in this tab. Never hands it to another browser.
     */
    private fun openEmbed(watchUrl: String) {
        if (android.os.Build.VERSION.SDK_INT >= 30) {
            val intent = Intent(Intent.ACTION_VIEW, watchUrl.toUri()).apply {
                addCategory(Intent.CATEGORY_BROWSABLE)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_REQUIRE_NON_BROWSER)
            }
            try {
                startActivity(intent)
                return
            } catch (_: android.content.ActivityNotFoundException) {
            }
        }
        navigateTo(watchUrl)
    }

    /**
     * The address as the toolbar shows it while not typing: the site in full strength and
     * the rest of the path dimmed, so it is clear at a glance which site this is.
     */
    private fun omniboxText(rawUrl: String): CharSequence {
        val shown = formatOmniboxDisplay(rawUrl)
        val cut = shown.indexOf('/')
        if (cut <= 0) return shown
        return android.text.SpannableString(shown).apply {
            setSpan(
                android.text.style.ForegroundColorSpan(currentPalette().secondaryText),
                cut, shown.length, android.text.Spanned.SPAN_EXCLUSIVE_EXCLUSIVE
            )
        }
    }

    private fun formatOmniboxDisplay(rawUrl: String): String {
        val trimmed = rawUrl.trim()
        if (trimmed.isEmpty()) return ""
        return try {
            val uri = trimmed.toUri()
            val host = uri.host?.removePrefix("www.") ?: return trimmed
            val path = uri.encodedPath?.takeIf { it.isNotEmpty() && it != "/" } ?: ""
            if (path.isEmpty()) host else "$host$path"
        } catch (_: Exception) {
            trimmed
        }
    }

    private fun submitCurrentOmnibox() {
        val query = etUrl.text.toString().trim()
        if (query.isEmpty()) return
        hideKeyboard()
        suggestionsScroll.visibility = View.GONE
        etUrl.clearFocus()
        submitOmniboxInput(query)
    }

    private fun submitOmniboxInput(input: String) {
        val trimmed = input.trim()
        if (OmniboxRouter.looksLikeUrl(trimmed)) {
            navigateTo(OmniboxRouter.normalizeUrl(trimmed))
        } else {
            performSearch(trimmed)
        }
    }

    private fun looksLikeUrl(input: String): Boolean = OmniboxRouter.looksLikeUrl(input)

    /** Page-initiated navigations (links, scripts, new windows) obey [NavigationPolicy]. */
    private fun pageMayOpen(url: String): Boolean {
        val allowed = NavigationPolicy.pageMayNavigate(currentTab().url, url)
        if (!allowed) {
            com.nirvana.browser.engine.DiagLog.i("NirvanaNav", "blocked page navigation to ${url.substringBefore(':')}: address")
        }
        return allowed
    }

    private fun stopLoading() {
        navGeneration.incrementAndGet()
        isLoading = false
        progressBar.cancel()
        btnRefresh.setImageResource(R.drawable.ic_refresh)
    }

    private var loadStartedAt = 0L

    private fun setLoadingState(loading: Boolean) {
        val wasLoading = isLoading
        isLoading = loading
        // One line per finished load, read by scripts/phone_survey.py for load times.
        if (loading && !wasLoading) loadStartedAt = android.os.SystemClock.elapsedRealtime()
        if (!loading && wasLoading && loadStartedAt > 0) {
            val fm = runCatching { nirvanaView.engine.getFrameMetrics() }.getOrNull()
            com.nirvana.browser.engine.DiagLog.i(
                "NirvanaLoad",
                "ms=${android.os.SystemClock.elapsedRealtime() - loadStartedAt} host=${com.nirvana.browser.engine.DiagLog.hostOf(currentTab().url)}" +
                    (fm?.let { " style=${it.styleMs.toInt()} layout=${it.layoutMs.toInt()} raster=${it.rasterMs.toInt()}" } ?: "")
            )
        }
        if (loading) progressBar.start() else if (wasLoading) progressBar.finish()
        val icon = if (loading) R.drawable.ic_stop else R.drawable.ic_refresh
        if (loading != wasLoading) {
            // Reload turns into stop (and back) with a quick spin and fade.
            btnRefresh.animate().cancel()
            btnRefresh.animate().alpha(0f).rotation(if (loading) 90f else -90f).setDuration(90).withEndAction {
                btnRefresh.setImageResource(icon)
                btnRefresh.rotation = if (loading) -90f else 90f
                btnRefresh.animate().alpha(1f).rotation(0f).setDuration(140).start()
            }.start()
        } else {
            btnRefresh.setImageResource(icon)
        }
    }

    private fun pushCurrentToBackStack(tab: BrowserTab) {
        if (!tab.isOnHome && tab.url.isNotEmpty()) {
            tab.backStack.add(
                HistoryStep(
                    url = tab.url,
                    isSearchSerp = tab.isSearchSerp,
                    searchQuery = tab.searchQuery,
                    cachedHtml = tab.cachedHtml,
                    scrollX = nirvanaView.pageScrollX,
                    scrollY = nirvanaView.pageScrollY,
                )
            )
            tab.forwardStack.clear()
        }
    }

    private fun performSearch(query: String, recordHistoryStep: Boolean = true) {
        val tab = currentTab()
        val engine = prefs.searchEngine
        val targetUrl = engine.searchUrl + URLEncoder.encode(query, "UTF-8")

        if (recordHistoryStep && !(tab.isSearchSerp && tab.searchQuery == query)) {
            pushCurrentToBackStack(tab)
        }

        tab.isOnHome = false
        tab.isSearchSerp = true
        tab.searchQuery = query
        tab.url = targetUrl
        tab.title = "$query - ${engine.displayName}"
        tab.readerModeActive = false
        tab.cachedHtml = null

        val myGen = navGeneration.incrementAndGet()
        val targetTabId = tab.id

        etUrl.setText(query)
        etUrl.clearFocus()
        suggestionsScroll.visibility = View.GONE
        updateTabUiState()
        setLoadingState(true)

        val tabEngine = nirvanaView.engineForTab(tab.nativeId)
        navExecutor.submit {
            configureTabEngine(tabEngine, tab)

            if (engine == SearchEngine.GOOGLE && prefs.hasGoogleCustomSearchConfig()) {
                val cseHtml = SmartSearchService.fetchGoogleCustomSearchSerpHtml(
                    query,
                    prefs.googleCseApiKey,
                    prefs.googleCseCx,
                    prefs.forceDarkWeb
                )
                if (!SmartSearchService.isUnavailableSerpHtml(cseHtml)) {
                    val safeHtml = cseHtml.orEmpty()
                    val applyNow = navGeneration.get() == myGen && tabs.any { it.id == targetTabId }
                    if (!applyNow) {
                        runOnUiThread { tabEngine.close() }
                        return@submit
                    }
                    tab.cachedHtml = safeHtml
                    tab.url = targetUrl
                    tabEngine.loadHtml(safeHtml, "")
                    tabEngine.render()
                    runOnUiThread {
                        tabEngine.close()
                        if (!tab.isIncognito) storage.recordHistory(tab.title, targetUrl)
                        if (currentTab().id != targetTabId) return@runOnUiThread
                        setLoadingState(false)
                        etUrl.setText(query)
                        nirvanaView.markContentLoaded()
                        nirvanaView.requestRender()
                        updateShieldBadge()
                        updateTabUiState()
                        toolbarScrollBehavior.resetVisible()
                        nirvanaView.postDelayed({ captureCurrentTabThumbnail() }, 180)
                    }
                    return@submit
                }
            }

            val snapPtr = tabEngine.beginNavPrefetch(targetUrl)
            val resPtr = tabEngine.executeNavPrefetch(snapPtr, targetUrl)
            val applyResult = navGeneration.get() == myGen && tabs.any { it.id == targetTabId }
            val navOk = tabEngine.commitNavResult(resPtr, applyResult)
            if (!applyResult) return@submit

            var finalNavOk = navOk
            if (finalNavOk) {
                // Follow the page's own redirects. A search check (Google's, Startpage's)
                // runs its script and then moves on to the results by itself, so while the
                // page still reads as a check its timers keep running, up to
                // SEARCH_CHECK_WAIT_MS, before the app judges it.
                var hops = 0
                var waitedMs = 0L
                while (hops < 3) {
                    tabEngine.stepTimers(40L)
                    waitedMs += 40L
                    val nextUrl = tabEngine.takeScriptNavigation()
                    if (nextUrl == null) {
                        if (waitedMs < 160L) continue
                        val stillCheck = SmartSearchService.isSearchWallOrEmpty(
                            engine, tabEngine.currentUrl ?: targetUrl, tabEngine.getPageTextSnippet(512)
                        )
                        if (!stillCheck || waitedMs >= SEARCH_CHECK_WAIT_MS) break
                        if (navGeneration.get() != myGen) return@submit
                        Thread.sleep(10L)
                        continue
                    }
                    val applyHop = navGeneration.get() == myGen && tabs.any { it.id == targetTabId }
                    if (!applyHop) return@submit
                    val hopSnap = tabEngine.beginNavPrefetch(nextUrl)
                    val hopRes = tabEngine.executeNavPrefetch(hopSnap, nextUrl)
                    val applyCommit = navGeneration.get() == myGen && tabs.any { it.id == targetTabId }
                    finalNavOk = tabEngine.commitNavResult(hopRes, applyCommit)
                    if (!applyCommit || !finalNavOk) break
                    hops++
                    waitedMs = 0L
                }
            }

            val snippet = if (finalNavOk) tabEngine.getPageTextSnippet(512) else ""
            val resolvedUrl = tabEngine.currentUrl ?: targetUrl
            val wantFallback = prefs.smartSearchFallback &&
                (!finalNavOk || SmartSearchService.isSearchWallOrEmpty(engine, resolvedUrl, snippet))
            val fallbackHtml = if (wantFallback) {
                SmartSearchService.fetchFormattedChromeSerpHtml(query, engine, prefs.forceDarkWeb)
            } else {
                null
            }
            // When the app's own results fetch fails too, the engine's page stays: a check
            // the person can answer on Google's own page beats an error page.
            val useFallback = fallbackHtml != null &&
                !(finalNavOk && SmartSearchService.isUnavailableSerpHtml(fallbackHtml))

            if (useFallback) {
                val serpHtml = fallbackHtml.orEmpty()
                tab.cachedHtml = serpHtml
                tab.url = targetUrl
                tabEngine.loadHtml(serpHtml, "")
                tabEngine.render()
                runOnUiThread {
                    tabEngine.close()
                    if (!tab.isIncognito) {
                        storage.recordHistory(tab.title, targetUrl)
                    }
                    if (currentTab().id != targetTabId) return@runOnUiThread
                    setLoadingState(false)
                    etUrl.setText(query)
                    nirvanaView.markContentLoaded()
                    nirvanaView.requestRender()
                    updateShieldBadge()
                    updateTabUiState()
                    toolbarScrollBehavior.resetVisible()
                    nirvanaView.postDelayed({ captureCurrentTabThumbnail() }, 180)
                }
            } else {
                val err = if (!finalNavOk) tabEngine.lastError else null
                val title = tabEngine.pageTitle ?: "$query - ${engine.displayName}"
                if (finalNavOk) {
                    tab.url = resolvedUrl
                    tab.title = title
                    if (!tab.isIncognito) {
                        storage.recordHistory(title, resolvedUrl)
                    }
                } else {
                    val errorHtml = buildErrorPageHtml(targetUrl, err ?: "Network error")
                    tabEngine.loadHtml(errorHtml, "")
                    tabEngine.render()
                }
                runOnUiThread {
                    tabEngine.close()
                    if (currentTab().id != targetTabId) return@runOnUiThread
                    setLoadingState(false)
                    updateShieldBadge()
                    if (finalNavOk) {
                        nirvanaView.markContentLoaded()
                        etUrl.setText(if (etUrl.hasFocus()) resolvedUrl else omniboxText(resolvedUrl))
                        nirvanaView.requestRender()
                        toolbarScrollBehavior.resetVisible()
                        nirvanaView.postDelayed({ captureCurrentTabThumbnail() }, 180)
                    } else {
                        nirvanaView.markContentLoaded()
                    nirvanaView.requestRender()
                    notice("Search failed: ${err ?: "Network error"}", long = true)
                    }
                    updateTabUiState()
                }
            }
        }
    }

    private fun navigateTo(url: String) {
        val tab = currentTab()
        if (!tab.isOnHome && tab.url != url) {
            pushCurrentToBackStack(tab)
        }
        loadUrlInternal(url)
    }

    private fun loadUrlInternal(url: String) {
        val tab = currentTab()
        // Kept so a link that turns out to be a file to download leaves the tab as it was.
        val before = HistoryStep(tab.url, tab.isSearchSerp, tab.searchQuery, tab.cachedHtml)
        val wasOnHome = tab.isOnHome
        tab.isOnHome = false
        tab.isSearchSerp = false
        tab.searchQuery = ""
        tab.cachedHtml = null
        tab.readerModeActive = false
        tab.url = url

        val myGen = navGeneration.incrementAndGet()
        val targetTabId = tab.id

        etUrl.setText(omniboxText(url))
        etUrl.clearFocus()
        suggestionsScroll.visibility = View.GONE
        updateTabUiState()
        setLoadingState(true)

        val tabEngine = nirvanaView.engineForTab(tab.nativeId)
        navExecutor.submit {
            configureTabEngine(tabEngine, tab)
            val t0 = android.os.SystemClock.elapsedRealtime()
            val snapPtr = tabEngine.beginNavPrefetch(url)
            val resPtr = tabEngine.executeNavPrefetch(snapPtr, url)
            val t1 = android.os.SystemClock.elapsedRealtime()
            val applyResult = navGeneration.get() == myGen && tabs.any { it.id == targetTabId }
            val success = tabEngine.commitNavResult(resPtr, applyResult)
            val t2 = android.os.SystemClock.elapsedRealtime()
            com.nirvana.browser.engine.DiagLog.i(
                "NirvanaPaint",
                "fetch=${t1 - t0}ms commit=${t2 - t1}ms first_paint=${t2 - t0}ms host=${com.nirvana.browser.engine.DiagLog.hostOf(url)} " +
                    tabEngine.lastLoadBreakdown()
            )
            if (!applyResult) return@submit

            // A file, not a page: download it and keep the page that linked to it.
            val download = if (success) null else tabEngine.takeDownloadOffer()
            if (download != null) {
                val fileUrl = runCatching { org.json.JSONObject(download).optString("url") }.getOrDefault(url)
                val cookie = tabEngine.cookieHeader(fileUrl)
                runOnUiThread {
                    tabEngine.close()
                    tab.isOnHome = wasOnHome
                    tab.url = before.url
                    tab.isSearchSerp = before.isSearchSerp
                    tab.searchQuery = before.searchQuery
                    tab.cachedHtml = before.cachedHtml
                    // The page was pushed as the step before the file; it is still the page.
                    if (!wasOnHome && tab.backStack.lastOrNull()?.url == before.url) tab.backStack.removeAt(tab.backStack.lastIndex)
                    if (currentTab().id != targetTabId) return@runOnUiThread
                    setLoadingState(false)
                    etUrl.setText(if (before.isSearchSerp) before.searchQuery else omniboxText(before.url))
                    val name = com.nirvana.browser.engine.Downloads.start(this, download, cookie) { id -> logDownload(download, currentTab().isIncognito, managerId = id) }
                    if (name != null) notice("Downloading $name", actionLabel = if (currentTab().isIncognito) null else "View") { showDownloadsSheet() }
                    else notice("Couldn't start the download", long = true)
                    updateTabUiState()
                }
                return@submit
            }

            val navError = if (!success) tabEngine.lastError else null
            val actualUrl = tabEngine.currentUrl ?: url
            val docTitle = tabEngine.pageTitle ?: (actualUrl.toUri().host ?: actualUrl)
            if (success) {
                tab.url = actualUrl
                tab.title = docTitle
                if (!tab.isIncognito) {
                    storage.recordHistory(docTitle, actualUrl)
                }
            } else {
                val errorHtml = buildErrorPageHtml(url, navError ?: "Connection failed")
                tabEngine.loadHtml(errorHtml, "")
                tabEngine.render()
            }

            runOnUiThread {
                tabEngine.close()
                if (currentTab().id != targetTabId) return@runOnUiThread
                setLoadingState(false)
                updateShieldBadge()
                if (success) {
                    nirvanaView.markContentLoaded()
                    etUrl.setText(if (etUrl.hasFocus()) actualUrl else omniboxText(actualUrl))
                    nirvanaView.requestRender()
                    toolbarScrollBehavior.resetVisible()
                    nirvanaView.postDelayed({ captureCurrentTabThumbnail() }, 180)
                } else {
                    nirvanaView.markContentLoaded()
                    nirvanaView.requestRender()
                    notice("Unable to load: ${navError ?: "Network error"}")
                }
                updateTabUiState()
            }
        }
    }

    private fun restoreHistoryStep(step: HistoryStep) {
        val tab = currentTab()
        // The page opens where it was left.
        nirvanaView.restoreScrollOnNextLoad(step.scrollX, step.scrollY)
        if (step.cachedHtml != null) {
            tab.isOnHome = false
            tab.isSearchSerp = step.isSearchSerp
            tab.searchQuery = step.searchQuery
            tab.url = step.url
            tab.cachedHtml = step.cachedHtml
            tab.readerModeActive = false
            etUrl.setText(if (step.isSearchSerp) step.searchQuery else omniboxText(step.url))
            updateTabUiState()
            nirvanaView.loadHtml(step.cachedHtml, "")
        } else if (step.isSearchSerp && step.searchQuery.isNotEmpty()) {
            performSearch(step.searchQuery, recordHistoryStep = false)
        } else {
            loadUrlInternal(step.url)
        }
    }

    private fun reloadCurrentTab() {
        val tab = currentTab()
        if (tab.isOnHome) {
            showHomeScreen()
        } else if (tab.isSearchSerp && tab.searchQuery.isNotEmpty()) {
            performSearch(tab.searchQuery, recordHistoryStep = false)
        } else if (tab.url.isNotEmpty()) {
            loadUrlInternal(tab.url)
        }
    }

    private fun navigateBack() {
        stopLoading()
        val tab = currentTab()
        if (tab.readerModeActive) {
            tab.readerModeActive = false
            reloadCurrentTab()
            return
        }
        // The page's own history entries (single-page app routes) come first.
        if (!tab.isOnHome && nirvanaView.historyStep(-1)) return
        if (tab.backStack.isNotEmpty()) {
            val prev = tab.backStack.removeAt(tab.backStack.size - 1)
            if (!tab.isOnHome && tab.url.isNotEmpty()) {
                tab.forwardStack.add(
                    HistoryStep(tab.url, tab.isSearchSerp, tab.searchQuery, tab.cachedHtml, nirvanaView.pageScrollX, nirvanaView.pageScrollY)
                )
            }
            restoreHistoryStep(prev)
        } else if (!tab.isOnHome) {
            if (tab.url.isNotEmpty()) {
                tab.forwardStack.add(
                    HistoryStep(tab.url, tab.isSearchSerp, tab.searchQuery, tab.cachedHtml, nirvanaView.pageScrollX, nirvanaView.pageScrollY)
                )
            }
            showHomeScreen()
        }
    }

    /** Long-press on Back: the tab's earlier pages, to jump several steps at once. */
    private fun showBackHistorySheet() {
        val tab = currentTab()
        val titles = storage.getHistory().associate { it.url to it.title }
        fun stepOf(url: String, isSearch: Boolean, query: String, title: String?) = BrowserListsSheet.BackStep(
            title = when {
                isSearch && query.isNotEmpty() -> query
                !title.isNullOrBlank() -> title
                else -> SiteIcons.hostOf(url) ?: url
            },
            url = url,
            isSearch = isSearch
        )
        val current = if (tab.isOnHome) null else stepOf(tab.url, tab.isSearchSerp, tab.searchQuery, tab.title)
        val steps = tab.backStack.asReversed().take(25).map { stepOf(it.url, it.isSearchSerp, it.searchQuery, titles[it.url]) }
        BrowserListsSheet.showBackHistory(this, currentPalette(), current, steps) { n -> jumpBack(n) }
    }

    /** Goes [stepsBack] pages back at once; the pages passed over move to Forward in order. */
    private fun jumpBack(stepsBack: Int) {
        val tab = currentTab()
        if (stepsBack < 1 || stepsBack > tab.backStack.size) return
        stopLoading()
        tab.readerModeActive = false
        if (!tab.isOnHome && tab.url.isNotEmpty()) {
            tab.forwardStack.add(HistoryStep(tab.url, tab.isSearchSerp, tab.searchQuery, tab.cachedHtml))
        }
        repeat(stepsBack - 1) { tab.forwardStack.add(tab.backStack.removeAt(tab.backStack.lastIndex)) }
        restoreHistoryStep(tab.backStack.removeAt(tab.backStack.lastIndex))
    }

    private fun navigateForward() {
        stopLoading()
        val tab = currentTab()
        if (!tab.isOnHome && nirvanaView.historyStep(1)) return
        if (tab.forwardStack.isNotEmpty()) {
            val next = tab.forwardStack.removeAt(tab.forwardStack.size - 1)
            if (!tab.isOnHome && tab.url.isNotEmpty()) {
                tab.backStack.add(
                    HistoryStep(tab.url, tab.isSearchSerp, tab.searchQuery, tab.cachedHtml, nirvanaView.pageScrollX, nirvanaView.pageScrollY)
                )
            }
            restoreHistoryStep(next)
        }
    }

    fun showHomeScreen() {
        val tab = currentTab()
        tab.isOnHome = true
        tab.isSearchSerp = false
        tab.url = ""
        tab.title = if (tab.isIncognito) "Private Tab" else "New Tab"
        tab.readerModeActive = false
        etUrl.setText("")
        etUrl.clearFocus()
        suggestionsScroll.visibility = View.GONE
        findInPageBar.visibility = View.GONE
        toolbarScrollBehavior.resetVisible()
        updateTabUiState()
        updateShieldBadge()
        renderRecentPages()
        animateHomeIn()
    }

    /** "Jump back in" cards on the start page; never in private tabs. */
    private fun renderRecentPages() {
        val pages = if (currentTab().isIncognito) emptyList() else HomeController.recentPages(storage.getHistory())
        HomeController.renderRecent(this, recentSection, pages, currentPalette()) { url -> navigateTo(url) }
    }

    /**
     * The start page's blocks rise into place one after another (logo, greeting, name,
     * search box, shortcuts, blocking card). With system animations off they just appear.
     */
    private fun animateHomeIn() {
        val column = homeLayout.getChildAt(0) as? android.view.ViewGroup ?: return
        val rise = Ui.dp(this, 18).toFloat()
        val ease = android.view.animation.DecelerateInterpolator(2f)
        for (i in 0 until column.childCount) {
            val child = column.getChildAt(i)
            child.animate().cancel()
            child.alpha = 0f
            child.translationY = rise
            child.animate()
                .alpha(1f)
                .translationY(0f)
                .setStartDelay(40L * i)
                .setDuration(420)
                .setInterpolator(ease)
                .start()
        }
    }

    /**
     * The start page has its own big search box, so the toolbar address field steps aside
     * there (as in Chrome) and comes back while typing or on any web page.
     */
    private fun syncOmniboxVisibility() {
        val hide = currentTab().isOnHome && !etUrl.hasFocus()
        omniboxContainer.visibility = if (hide) View.INVISIBLE else View.VISIBLE
    }

    private fun updateTabUiState() {
        val tab = currentTab()
        val pal = currentPalette()
        backToTop.enabled = !tab.isOnHome
        syncOmniboxVisibility()
        if (tab.isOnHome) {
            homeContainer.animate().cancel()
            homeContainer.alpha = 1f
            homeContainer.visibility = View.VISIBLE
            nirvanaView.visibility = View.GONE
            ivEngineBadge.visibility = View.VISIBLE
            ivSecurityLock.visibility = View.GONE
            HomeController.bindEngineLogo(ivEngineBadge, prefs.searchEngine, pal)
        } else {
            // Leaving the start page: it fades away over the page instead of vanishing.
            // (When it is already fading, that fade hides it.)
            if (homeContainer.visibility == View.VISIBLE && homeContainer.alpha == 1f) {
                homeContainer.animate().cancel()
                homeContainer.animate().alpha(0f).setStartDelay(0).setDuration(180).withEndAction {
                    if (!currentTab().isOnHome) homeContainer.visibility = View.GONE
                    homeContainer.alpha = 1f
                }.start()
            }
            nirvanaView.visibility = View.VISIBLE
            ivEngineBadge.visibility = View.GONE
            ivSecurityLock.visibility = View.VISIBLE
            val isHttps = tab.url.startsWith("https://")
            ivSecurityLock.setImageResource(if (isHttps) R.drawable.ic_lock else R.drawable.ic_lock_open)
            ivSecurityLock.setColorFilter(
                if (isHttps) pal.secondaryText else pal.dangerColor
            )
        }

        // The native session is the source of truth for the badge; never under-report the model.
        val countText = getString(R.string.count_value, maxOf(tabs.size, nirvanaView.tabCount()))
        if (tvTabCount.text?.toString() != countText && !tvTabCount.text.isNullOrEmpty()) {
            // A small bump when the number of tabs changes.
            tvTabCount.animate().cancel()
            tvTabCount.scaleX = 1.3f
            tvTabCount.scaleY = 1.3f
            tvTabCount.animate().scaleX(1f).scaleY(1f).setDuration(260)
                .setInterpolator(android.view.animation.OvershootInterpolator(2.5f)).start()
        }
        tvTabCount.text = countText
        val canGoBack = tab.backStack.isNotEmpty() || !tab.isOnHome
        btnBack.isEnabled = canGoBack
        btnBack.alpha = if (canGoBack) 1.0f else 0.32f

        btnForward.isEnabled = tab.forwardStack.isNotEmpty()
        btnForward.alpha = if (btnForward.isEnabled) 1.0f else 0.32f

        val isBookmarked = !tab.isOnHome && storage.isBookmarked(tab.url)
        btnBookmark.setImageResource(if (isBookmarked) R.drawable.ic_star_filled else R.drawable.ic_star_outline)
        btnBookmark.alpha = 1.0f

        applyThemeStyling()
        if (isBookmarked) {
            btnBookmark.setColorFilter(pal.accentColor)
        }
    }

    private fun selectSearchEngine(engine: SearchEngine) {
        prefs.searchEngine = engine
        updateEnginePillsUi()
        updateSearchHints()
        updateTabUiState()
        notice("Searching with ${engine.displayName}")
    }

    private fun updateEnginePillsUi() {
        val pal = currentPalette()
        HomeController.bindEngineLogo(ivHomeSearchIcon, prefs.searchEngine, pal)
        if (currentTab().isOnHome) HomeController.bindEngineLogo(ivEngineBadge, prefs.searchEngine, pal)
    }

    private fun updateSearchHints() {
        val name = prefs.searchEngine.displayName
        etUrl.hint = if (currentTab().isIncognito) "Search privately with $name" else "Search or type a web address"
        tvHomeSearchPlaceholder.text = if (currentTab().isIncognito) "Search privately" else "Search or type a web address"
        btnHomeEngine.contentDescription = "Search engine: $name. Tap to change."
    }

    private fun updateShieldBadge() {
        val blockedCount = nirvanaView.engine.getBlockedRequestsCount()
        if (blockedCount > 0) {
            tvBlockedBadge.visibility = View.VISIBLE
            tvBlockedBadge.text = if (blockedCount > 99) "99+" else blockedCount.toString()
        } else {
            tvBlockedBadge.visibility = View.GONE
        }
        val active = nirvanaView.engine.isAdBlockEnabled()
        tvHomeShieldTitle.text = if (active) "Ad and tracker blocking is on" else "Ad and tracker blocking is off"
        tvHomeShieldSub.text = when {
            !active -> "Tap to turn it back on"
            blockedCount == 0L -> "Nothing blocked on this tab yet"
            blockedCount == 1L -> "1 request blocked on this tab"
            else -> "$blockedCount requests blocked on this tab"
        }
    }

    private fun rebuildHomeShortcutsGrid() {
        HomeController.renderShortcutsGrid(
            activity = this,
            container = shortcutsGridContainer,
            shortcuts = storage.getShortcuts(),
            showShortcuts = prefs.showShortcuts,
            palette = currentPalette(),
            onOpenUrl = { url -> navigateTo(url) },
            onRemoveShortcut = { idx ->
                val list = storage.getShortcuts().toMutableList()
                if (idx in list.indices) {
                    list.removeAt(idx)
                    storage.saveShortcuts(list)
                    rebuildHomeShortcutsGrid()
                }
            },
            onAddShortcutClick = { showAddShortcutDialog() },
            onMoveShortcut = { from, to ->
                storage.saveShortcuts(HomeController.moved(storage.getShortcuts(), from, to))
                rebuildHomeShortcutsGrid()
            },
            onOpenInNewTab = { url ->
                createNewTab(currentTab().isIncognito)
                navigateTo(url)
            },
            onEditShortcut = { idx ->
                val list = storage.getShortcuts().toMutableList()
                val old = list.getOrNull(idx) ?: return@renderShortcutsGrid
                PageDialogs.showAddShortcutSheet(this, currentPalette(), old.title, old.url) { title, finalUrl ->
                    val fresh = storage.getShortcuts().toMutableList()
                    val at = fresh.indexOfFirst { it.url == old.url && it.title == old.title }.takeIf { it >= 0 } ?: return@showAddShortcutSheet
                    fresh[at] = ShortcutItem(title, finalUrl, storage.inferIconKey(finalUrl), HomeController.inferShortcutColorHex(finalUrl, storage))
                    storage.saveShortcuts(fresh)
                    rebuildHomeShortcutsGrid()
                    notice("Shortcut updated")
                }
            }
        )
    }

    private fun showAddShortcutDialog(prefillTitle: String = "", prefillUrl: String = "") {
        PageDialogs.showAddShortcutSheet(this, currentPalette(), prefillTitle, prefillUrl) { title, finalUrl ->
            val key = storage.inferIconKey(finalUrl)
            val colorHex = HomeController.inferShortcutColorHex(finalUrl, storage)
            val list = storage.getShortcuts().toMutableList()
            list.removeAll { it.url == finalUrl }
            list.add(0, ShortcutItem(title, finalUrl, key, colorHex))
            storage.saveShortcuts(list)
            rebuildHomeShortcutsGrid()
            notice("Added to start page")
        }
    }

    private fun scheduleOmniboxSuggestions(query: String) {
        val q = query.trim()
        val currentGen = ++suggestGen
        val here = currentTab()
        if (q.isEmpty() || (!here.isOnHome && !here.isSearchSerp && q == here.url)) {
            renderOmniboxZeroState()
            return
        }

        val localMatches = mutableListOf<Triple<Int, String, String>>()
        val ranked = HistoryIndex.query(q, 3)
        if (ranked != null) {
            for (s in ranked) {
                val icon = if (s.bookmark) R.drawable.ic_star_filled else R.drawable.ic_history
                localMatches.add(Triple(icon, s.title.ifBlank { s.url }, s.url))
            }
        } else {
            // No engine index (library missing): plain substring search of the stored lists.
            for (b in storage.getBookmarks()) {
                if (b.title.contains(q, true) || b.url.contains(q, true)) {
                    localMatches.add(Triple(R.drawable.ic_star_filled, b.title, b.url))
                }
            }
            for (h in storage.getHistory()) {
                if (h.title.contains(q, true) || h.url.contains(q, true)) {
                    if (localMatches.none { it.third == h.url }) {
                        localMatches.add(Triple(R.drawable.ic_history, h.title, h.url))
                    }
                }
            }
        }

        suggestExecutor.submit {
            val webSuggestions = SmartSearchService.fetchSuggestions(q)
            if (suggestGen != currentGen) return@submit
            runOnUiThread {
                if (!etUrl.hasFocus() || suggestGen != currentGen) return@runOnUiThread
                renderSuggestionsPanel(q, webSuggestions, localMatches.take(3))
            }
        }
    }

    /**
     * What the focused address bar shows before anything is typed: the page you're on (copy
     * or share it), Paste and go when the clipboard holds text, and your latest sites.
     */
    private fun renderOmniboxZeroState() {
        val pal = currentPalette()
        val tab = currentTab()
        fun dp(v: Int) = Ui.dp(this, v)
        suggestionsPanel.removeAllViews()
        var count = 0

        if (!tab.isOnHome && tab.url.isNotEmpty()) {
            val card = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                background = Ui.rounded(pal.controlBg, dp(18).toFloat())
                setPadding(dp(12), dp(10), dp(6), dp(10))
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                    setMargins(dp(8), dp(6), dp(8), dp(6))
                }
            }
            val icon = ImageView(this).apply {
                layoutParams = LinearLayout.LayoutParams(dp(24), dp(24)).apply { marginEnd = dp(12) }
            }
            SiteIcons.bind(icon, tab.url, null, tab.title, pal, fetch = false)
            card.addView(icon)
            val col = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            }
            col.addView(Ui.text(this, TextRole.BODY_STRONG, pal.primaryText,
                if (tab.isSearchSerp) tab.searchQuery else tab.title.ifBlank { SiteIcons.hostOf(tab.url) ?: tab.url }, 1))
            col.addView(Ui.text(this, TextRole.SUPPORTING, pal.secondaryText, formatOmniboxDisplay(tab.url), 1).apply {
                setPadding(0, dp(2), 0, 0)
            })
            card.addView(col)
            fun action(res: Int, label: String, onTap: () -> Unit) = ImageView(this).apply {
                setImageResource(res)
                setColorFilter(pal.accentColor)
                val pad = dp(10)
                setPadding(pad, pad, pad, pad)
                layoutParams = LinearLayout.LayoutParams(dp(40), dp(40))
                background = Ui.ripple(pal, null, dp(20).toFloat())
                contentDescription = label
                setOnClickListener { onTap() }
            }
            card.addView(action(R.drawable.ic_copy, "Copy link") {
                copyToClipboard("Link", tab.url, "Link copied")
                etUrl.clearFocus()
                hideKeyboard()
            })
            card.addView(action(R.drawable.ic_share, "Share") {
                etUrl.clearFocus()
                hideKeyboard()
                showShareSheet()
            })
            suggestionsPanel.addView(card)
            count++
        }

        // Only the clip's type is read here (no "pasted from clipboard" notice); the text is
        // read when the row is tapped.
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val hasText = try {
            cm.hasPrimaryClip() && cm.primaryClipDescription?.let {
                it.hasMimeType(android.content.ClipDescription.MIMETYPE_TEXT_PLAIN) ||
                    it.hasMimeType(android.content.ClipDescription.MIMETYPE_TEXT_URILIST) ||
                    it.hasMimeType(android.content.ClipDescription.MIMETYPE_TEXT_HTML)
            } == true
        } catch (_: SecurityException) {
            false
        }
        if (hasText) {
            suggestionsPanel.addView(buildSuggestionRow(R.drawable.ic_copy, "Paste and go", null) {
                val text = try {
                    cm.primaryClip?.getItemAt(0)?.coerceToText(this)?.toString()?.trim().orEmpty()
                } catch (_: SecurityException) {
                    ""
                }
                if (text.isEmpty()) {
                    notice("The clipboard is empty")
                } else {
                    hideKeyboard()
                    suggestionsScroll.visibility = View.GONE
                    submitOmniboxInput(text.take(2048))
                }
            })
            count++
        }

        if (!tab.isIncognito) {
            val seen = mutableSetOf<String>()
            val recent = storage.getHistory().filter { h ->
                h.url != tab.url && h.url.startsWith("http") && seen.add(SiteIcons.hostOf(h.url) ?: h.url)
            }.take(4)
            if (recent.isNotEmpty()) {
                suggestionsPanel.addView(Ui.text(this, TextRole.LABEL, pal.secondaryText, "Recent").apply {
                    setPadding(dp(16), dp(10), dp(16), dp(4))
                })
                for (h in recent) {
                    suggestionsPanel.addView(buildSuggestionRow(R.drawable.ic_history, h.title.ifBlank { h.url }, h.url) {
                        hideKeyboard()
                        suggestionsScroll.visibility = View.GONE
                        navigateTo(h.url)
                    })
                    count++
                }
            }
        }
        suggestionsScroll.visibility = if (count > 0) View.VISIBLE else View.GONE
    }

    private fun renderSuggestionsPanel(
        query: String,
        webSuggestions: List<String>,
        localMatches: List<Triple<Int, String, String>>
    ) {
        suggestionsPanel.removeAllViews()
        var count = 0

        val isUrl = looksLikeUrl(query)
        val primaryLabel = if (isUrl) "Open $query" else "Search \"$query\""
        suggestionsPanel.addView(
            buildSuggestionRow(
                iconRes = if (isUrl) R.drawable.ic_globe else R.drawable.ic_search,
                title = primaryLabel,
                subtitle = null
            ) {
                hideKeyboard()
                suggestionsScroll.visibility = View.GONE
                submitOmniboxInput(query)
            }
        )
        count++

        for ((iconRes, title, targetUrl) in localMatches) {
            suggestionsPanel.addView(
                buildSuggestionRow(iconRes = iconRes, title = title, subtitle = targetUrl) {
                    hideKeyboard()
                    suggestionsScroll.visibility = View.GONE
                    navigateTo(targetUrl)
                }
            )
            count++
        }

        for (s in webSuggestions) {
            if (s.equals(query, ignoreCase = true)) continue
            suggestionsPanel.addView(
                buildSuggestionRow(iconRes = R.drawable.ic_search, title = s, subtitle = null) {
                    hideKeyboard()
                    suggestionsScroll.visibility = View.GONE
                    performSearch(s)
                }
            )
            count++
            if (count >= 7) break
        }

        if (!isUrl) suggestionsPanel.addView(buildOtherEnginesRow(query))

        suggestionsScroll.visibility = if (count > 0) View.VISIBLE else View.GONE
    }

    /** "Search with": one-tap chips that run this search once on another engine. */
    private fun buildOtherEnginesRow(query: String): View {
        val pal = currentPalette()
        fun dp(v: Int) = Ui.dp(this, v)
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(14), dp(8), dp(14), dp(10))
        }
        row.addView(Ui.text(this, TextRole.LABEL, pal.secondaryText, "Search with", 1).apply {
            setPadding(0, 0, dp(10), 0)
        })
        for (engine in SearchEngine.entries) {
            if (engine == prefs.searchEngine) continue
            val chip = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                val r = dp(16).toFloat()
                background = Ui.ripple(pal, Ui.rounded(pal.controlBg, r), r)
                setPadding(dp(10), dp(6), dp(12), dp(6))
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                    .apply { marginEnd = dp(8) }
                contentDescription = "Search ${engine.displayName} for $query"
                isClickable = true
                setOnClickListener {
                    hideKeyboard()
                    suggestionsScroll.visibility = View.GONE
                    navigateTo(engine.searchUrl + URLEncoder.encode(query, "UTF-8"))
                }
            }
            chip.addView(ImageView(this).apply {
                layoutParams = LinearLayout.LayoutParams(dp(16), dp(16)).apply { marginEnd = dp(6) }
                SiteIcons.bind(this, engine.homeUrl, null, engine.displayName, pal, fetch = false)
            })
            chip.addView(Ui.text(this, TextRole.SUPPORTING, pal.primaryText, engine.displayName, 1))
            Ui.pressScale(chip, 0.94f)
            row.addView(chip)
        }
        return android.widget.HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_NEVER
            addView(row)
        }
    }

    private fun buildSuggestionRow(
        iconRes: Int,
        title: String,
        subtitle: String?,
        onClick: () -> Unit
    ): View {
        val pal = currentPalette()
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = Ui.dp(this@MainActivity, 52)
            setPadding(Ui.dp(this@MainActivity, 12), Ui.dp(this@MainActivity, 6), Ui.dp(this@MainActivity, 6), Ui.dp(this@MainActivity, 6))
            background = Ui.ripple(pal)
            isClickable = true
            setOnClickListener { onClick() }
        }
        val siteIcon = subtitle?.let { SiteIcons.cached(this, it) }
        // Each suggestion's icon sits in a soft round well.
        val well = FrameLayout(this).apply {
            background = Ui.oval(pal.controlBg)
            layoutParams = LinearLayout.LayoutParams(Ui.dp(this@MainActivity, 36), Ui.dp(this@MainActivity, 36)).apply {
                marginEnd = Ui.dp(this@MainActivity, 14)
            }
        }
        val iv = ImageView(this).apply {
            layoutParams = FrameLayout.LayoutParams(Ui.dp(this@MainActivity, 18), Ui.dp(this@MainActivity, 18), Gravity.CENTER)
            if (siteIcon != null) {
                setImageDrawable(siteIcon)
            } else {
                setImageResource(iconRes)
                setColorFilter(if (iconRes == R.drawable.ic_star_filled) pal.accentColor else pal.secondaryText)
            }
        }
        val textCol = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        textCol.addView(Ui.text(this, TextRole.BODY, pal.primaryText, title, 1))
        if (!subtitle.isNullOrEmpty()) {
            textCol.addView(Ui.text(this, TextRole.SUPPORTING, pal.secondaryText, formatOmniboxDisplay(subtitle), 1).apply {
                setPadding(0, Ui.dp(this@MainActivity, 2), 0, 0)
            })
        }
        well.addView(iv)
        row.addView(well)
        row.addView(textCol)
        // Copy the suggestion into the address field to keep editing it, as other browsers do.
        val fillText = subtitle ?: title.takeUnless { it.startsWith("Search \"") || it.startsWith("Open ") }
        if (fillText != null) {
            row.addView(ImageView(this).apply {
                setImageResource(R.drawable.ic_arrow_insert)
                setColorFilter(pal.secondaryText)
                val pad = Ui.dp(this@MainActivity, 11)
                setPadding(pad, pad, pad, pad)
                layoutParams = LinearLayout.LayoutParams(Ui.dp(this@MainActivity, 42), Ui.dp(this@MainActivity, 42))
                background = Ui.ripple(pal, null, Ui.dp(this@MainActivity, 21).toFloat())
                contentDescription = "Edit $fillText"
                setOnClickListener {
                    etUrl.setText(fillText)
                    etUrl.setSelection(etUrl.text.length)
                }
            })
        }
        return row
    }

    private fun createNewTab(isIncognito: Boolean) {
        captureCurrentTabThumbnail()
        stopLoading()
        val nativeId = nirvanaView.createTab(isIncognito)
        val tab = BrowserTab(
            id = nextTabId++,
            title = if (isIncognito) "Private Tab" else "New Tab",
            isIncognito = isIncognito,
            isOnHome = true,
            nativeId = nativeId,
            desktopMode = prefs.desktopModeDefault
        )
        tabs.add(tab)
        activeTabIndex = tabs.lastIndex
        nirvanaView.engineForTab(nativeId).use { configureTabEngine(it, tab) }
        showHomeScreen()
        updateTabUiState()
        notice(if (isIncognito) "Private tab opened" else "New tab opened")
    }

    private fun switchToTab(index: Int) {
        if (index !in tabs.indices) return
        if (index != activeTabIndex) {
            captureCurrentTabThumbnail()
        }
        stopLoading()
        activeTabIndex = index
        val tab = currentTab()
        etUrl.setText(if (tab.isSearchSerp) tab.searchQuery else omniboxText(tab.url))
        val needsRestore = nirvanaView.selectTab(tab.nativeId)
        toolbarScrollBehavior.resetVisible()
        updateTabUiState()
        if (tab.isOnHome) {
            showHomeScreen()
        } else if (needsRestore) {
            restoreTabAsync(tab)
        } else {
            nirvanaView.requestRender()
        }
    }

    /**
     * Rebuilds an evicted background tab off the UI thread and re-navigates it,
     * then blits its frame. The tab keeps its scroll and history across the switch.
     */
    private fun restoreTabAsync(tab: BrowserTab) {
        val tabEngine = nirvanaView.engineForTab(tab.nativeId)
        setLoadingState(true)
        navExecutor.submit {
            val needsNavigation = nirvanaView.restoreTab(tab.nativeId)
            configureTabEngine(tabEngine, tab)
            val cached = tab.cachedHtml
            if (needsNavigation && cached == null && tab.url.isNotEmpty()) {
                val snapPtr = tabEngine.beginNavPrefetch(tab.url)
                val resPtr = tabEngine.executeNavPrefetch(snapPtr, tab.url)
                tabEngine.commitNavResult(resPtr, true)
            }
            val title = tabEngine.pageTitle
            runOnUiThread {
                tabEngine.close()
                if (currentTab().id != tab.id) return@runOnUiThread
                setLoadingState(false)
                if (cached != null) {
                    nirvanaView.loadHtml(cached, "")
                } else {
                    if (title != null) tab.title = title
                    nirvanaView.requestRender()
                }
                updateTabUiState()
            }
        }
    }

    private fun closeTabAt(index: Int) {
        if (index !in tabs.indices) return
        stopLoading()
        val closing = tabs[index]
        if (rememberClosed(closing)) notice("Tab closed", actionLabel = "Undo") { reopenClosedTab() }
        TabThumbnailStore.remove(closing.id)
        // Private tabs never outlive their jar: wipe cookies/storage before closing.
        if (closing.isIncognito) nirvanaView.clearTabData(closing.nativeId)
        if (tabs.size <= 1) {
            nirvanaView.closeTab(closing.nativeId)
            val nativeId = nirvanaView.createTab(false)
            tabs[0] = BrowserTab(
                id = nextTabId++,
                title = "New Tab",
                isOnHome = true,
                nativeId = nativeId,
                desktopMode = prefs.desktopModeDefault
            )
            activeTabIndex = 0
            showHomeScreen()
            updateTabUiState()
            return
        }
        if (activeTabIndex == index) {
            val newActiveNative = nirvanaView.closeTab(closing.nativeId)
            tabs.removeAt(index)
            activeTabIndex = tabs.indexOfFirst { it.nativeId == newActiveNative }
                .coerceIn(0, tabs.lastIndex)
            val tab = currentTab()
            etUrl.setText(if (tab.isSearchSerp) tab.searchQuery else omniboxText(tab.url))
            val needsRestore = nirvanaView.selectTab(tab.nativeId)
            if (tab.isOnHome) {
                showHomeScreen()
            } else if (needsRestore) {
                updateTabUiState()
                restoreTabAsync(tab)
            } else {
                updateTabUiState()
                nirvanaView.requestRender()
            }
        } else {
            nirvanaView.closeTab(closing.nativeId)
            tabs.removeAt(index)
            if (activeTabIndex > index) activeTabIndex--
            updateTabUiState()
        }
    }

    /** Closes every normal or every private tab; normal ones can still come back one by one. */
    private fun closeAllTabs(isIncognito: Boolean) {
        val count = tabs.count { it.isIncognito == isIncognito }
        if (count == 0) return
        for (i in tabs.indices.reversed()) {
            if (i in tabs.indices && tabs[i].isIncognito == isIncognito) closeTabAt(i)
        }
        // Closing the last tab leaves a fresh one; with private tabs gone, land on a normal tab.
        if (isIncognito && currentTab().isIncognito) {
            val normal = tabs.indexOfFirst { !it.isIncognito }
            if (normal >= 0) switchToTab(normal)
        }
        if (isIncognito) notice(if (count == 1) "Private tab closed" else "$count private tabs closed, their data is gone")
        else notice(if (count == 1) "1 tab closed" else "$count tabs closed",
            actionLabel = if (closedTabs.isNotEmpty()) "Reopen one" else null) { reopenClosedTab() }
    }

    /**
     * Bottom bar swipe: the next ([dir] +1) or previous tab on the same side (normal or
     * private), with the page sliding in from that side; at either end the bar nudges.
     */
    private fun swipeToNeighbourTab(dir: Int) {
        val private = currentTab().isIncognito
        val side = tabs.indices.filter { tabs[it].isIncognito == private }
        val pos = side.indexOf(activeTabIndex)
        val target = side.getOrNull(pos + dir)
        val shift = Ui.dp(this, 48).toFloat()
        if (target == null) {
            bottomNavBar.animate().cancel()
            bottomNavBar.animate().translationX(-dir * shift / 4).setDuration(90).withEndAction {
                bottomNavBar.animate().translationX(0f).setDuration(160).start()
            }.start()
            return
        }
        bottomNavBar.performHapticFeedback(android.view.HapticFeedbackConstants.VIRTUAL_KEY)
        switchToTab(target)
        val page = if (currentTab().isOnHome) homeContainer else nirvanaView
        page.animate().cancel()
        page.translationX = dir * shift
        page.alpha = 0.6f
        page.animate().translationX(0f).alpha(1f).setDuration(220)
            .setInterpolator(android.view.animation.DecelerateInterpolator(2f)).start()
        val title = currentTab().let { if (it.isOnHome) (if (it.isIncognito) "Private tab" else "New tab") else it.title.ifBlank { SiteIcons.hostOf(it.url) ?: it.url } }
        notice("Tab ${side.indexOf(target) + 1} of ${side.size}: $title")
    }

    /** Long-press on the tab counter: new tab, new private tab, close this tab, reopen. */
    private fun showTabQuickActions() {
        val pal = currentPalette()
        val f = BrowserListsSheet.frame(this, pal, if (tabs.size == 1) "1 tab open" else "${tabs.size} tabs open")
        fun row(icon: Int, title: String, well: Int, color: Int = pal.primaryText, run: () -> Unit) {
            val r = Ui.row(this, pal, icon, title, titleColor = color, iconWell = well) {
                f.dialog.dismiss()
                run()
            }
            r.setPadding(Ui.dp(this, 20), r.paddingTop, Ui.dp(this, 20), r.paddingBottom)
            f.body.addView(r)
        }
        row(R.drawable.ic_add, "New tab", Ui.Wells.INDIGO) { createNewTab(false) }
        row(R.drawable.ic_incognito, getString(R.string.new_private_tab), Ui.Wells.VIOLET) { createNewTab(true) }
        closedTabs.firstOrNull()?.let { c ->
            row(R.drawable.ic_undo, "Reopen ${c.title.ifBlank { SiteIcons.hostOf(c.url) ?: "closed tab" }}", Ui.Wells.ORANGE) { reopenClosedTab() }
        }
        row(R.drawable.ic_close, "Close this tab", Ui.Wells.RED, pal.dangerColor) { closeActiveTab() }
        f.dialog.show()
    }

    private fun closeActiveTab() {
        closeTabAt(activeTabIndex)
    }

    private fun showTabsSheet() {
        captureCurrentTabThumbnail()
        TabSwitcherSheet.show(
            activity = this,
            tabs = tabs,
            activeIndex = activeTabIndex,
            palette = currentPalette(),
            callbacks = object : TabSwitcherSheet.Callbacks {
                override fun onSwitchTab(index: Int) = switchToTab(index)
                override fun onCloseTab(index: Int) = closeTabAt(index)
                override fun onNewTab(isIncognito: Boolean) = createNewTab(isIncognito)
                override fun onSwipedClosed() {
                    if (tabs.size > 1) showTabsSheet()
                }
                override fun onReopenClosed() = reopenClosedTab()
                override fun onCloseAll(isIncognito: Boolean) = closeAllTabs(isIncognito)
            },
            closedTitle = closedTabs.firstOrNull()?.let { it.title.ifBlank { SiteIcons.hostOf(it.url) ?: it.url } }
        )
    }

    private fun showOverflowSheet() {
        val tab = currentTab()
        val state = OverflowMenuSheet.State(
            tab = tab,
            canGoForward = tab.forwardStack.isNotEmpty(),
            isBookmarked = !tab.isOnHome && storage.isBookmarked(tab.url),
            isLoading = isLoading,
            forceDarkWeb = prefs.forceDarkWeb,
            textZoomPercent = prefs.textZoomPercent
        )
        OverflowMenuSheet.show(
            activity = this,
            state = state,
            palette = currentPalette(),
            callbacks = object : OverflowMenuSheet.Callbacks {
                override fun onForward() = navigateForward()
                override fun onToggleBookmark() = toggleCurrentBookmark()
                override fun onShare() = showShareSheet()
                override fun onPinToHome() {
                    if (tab.isOnHome || tab.url.isEmpty()) showAddShortcutDialog()
                    else showAddShortcutDialog(tab.title, tab.url)
                }
                override fun onReloadOrStop() {
                    if (isLoading) stopLoading() else reloadCurrentTab()
                }
                override fun onNewTab() = createNewTab(false)
                override fun onNewPrivateTab() = createNewTab(true)
                override fun onOpenBookmarks() = showBookmarksSheet()
                override fun onOpenHistory() = showHistorySheet()
                override fun onOpenDownloads() = showDownloadsSheet()
                override fun onSetTextZoom(percent: Int) {
                    prefs.textZoomPercent = percent
                    nirvanaView.userZoomFactor = percent / 100f
                }
                override fun onFindInPage() = openFindInPageBar()
                override fun onSaveAsPdf() = saveCurrentPageAsPdf()
                override fun onToggleDesktopMode() {
                    tab.desktopMode = !tab.desktopMode
                    notice(if (tab.desktopMode) "Showing desktop site" else "Showing mobile site")
                    reloadCurrentTab()
                }
                override fun onToggleDarkWeb() {
                    prefs.forceDarkWeb = !prefs.forceDarkWeb
                    applyPrefsToUiAndEngine()
                    notice(if (prefs.forceDarkWeb) "Dark web pages on" else "Dark web pages off")
                }
                override fun onToggleReaderMode() = toggleReaderMode()
                override fun onClearBrowsingData() {
                    PageDialogs.showClearDataConfirm(this@MainActivity, currentPalette()) {
                        storage.clearHistory()
                        forEachTabEngine { eng ->
                            eng.clearCookies()
                            eng.clearStorage()
                            eng.clearImageCache()
                        }
                        TabThumbnailStore.clear()
                        notice("Browsing data cleared")
                    }
                }
                override fun onOpenSettings(anchor: View) {
                    // Settings grows out of the row that was tapped.
                    val options = ActivityOptionsCompat.makeClipRevealAnimation(
                        anchor, 0, 0, anchor.width, anchor.height
                    )
                    settingsLauncher.launch(Intent(this@MainActivity, SettingsActivity::class.java), options)
                }
            }
        )
    }

    private fun toggleCurrentBookmark() {
        val tab = currentTab()
        if (tab.isOnHome || tab.url.isEmpty()) {
            showBookmarksSheet()
            return
        }
        val added = storage.toggleBookmark(tab.title, tab.url)
        updateTabUiState()
        if (added) {
            // The star pops as it fills.
            btnBookmark.animate().cancel()
            btnBookmark.scaleX = 0.6f
            btnBookmark.scaleY = 0.6f
            btnBookmark.animate().scaleX(1f).scaleY(1f).setDuration(320)
                .setInterpolator(android.view.animation.OvershootInterpolator(3f)).start()
            btnBookmark.performHapticFeedback(android.view.HapticFeedbackConstants.VIRTUAL_KEY)
        }
        notice(if (added) "Bookmark saved" else "Bookmark removed")
    }

    private fun showBookmarksSheet() {
        val tab = currentTab()
        BrowserListsSheet.showBookmarks(
            activity = this,
            bookmarks = storage.getBookmarks().toMutableList(),
            currentTab = tab,
            palette = currentPalette(),
            onOpenUrl = { url -> navigateTo(url) },
            onAddBookmark = {
                storage.toggleBookmark(tab.title, tab.url)
                updateTabUiState()
                notice("Bookmark saved")
            },
            onDeleteBookmark = { item ->
                val updated = storage.getBookmarks().filterNot { it.url == item.url }
                storage.saveBookmarks(updated)
                updateTabUiState()
            },
            onLongPress = { url, title -> showLinkActions(url, title, null) }
        )
    }

    private fun showHistorySheet() {
        val history = storage.getHistory().take(40).toMutableList()
        BrowserListsSheet.showHistory(
            activity = this,
            history = history,
            palette = currentPalette(),
            onOpenUrl = { url -> navigateTo(url) },
            onClearAll = {
                storage.clearHistory()
                notice("History cleared")
            },
            onDeleteItem = { item ->
                val updated = storage.getHistory().filterNot { it.url == item.url && it.visitedAt == item.visitedAt }
                storage.saveHistory(updated)
            },
            onLongPress = { url, title -> showLinkActions(url, title, null) }
        )
    }

    private fun showSearchEngineSheet() {
        BrowserListsSheet.showSearchEngines(
            activity = this,
            selected = prefs.searchEngine,
            palette = currentPalette(),
            onSelect = { engine -> selectSearchEngine(engine) }
        )
    }

    private fun saveCurrentPageAsPdf() {
        val tab = currentTab()
        if (tab.isOnHome) {
            notice("Open a web page first")
            return
        }
        val bytes = runCatching { nirvanaView.engine.exportPdf() }.getOrNull()
        if (bytes == null || bytes.isEmpty()) {
            notice("Wait for the page to load, then try again")
            return
        }
        pendingPdf = bytes
        val name = (tab.title.ifBlank { "page" })
            .replace(Regex("[\\/:*?\"<>|]"), " ").trim().take(80).ifEmpty { "page" }
        savePdfLauncher.launch("$name.pdf")
    }

    private fun openFindInPageBar() {
        if (currentTab().isOnHome) {
            notice("Open a web page first")
            return
        }
        findInPageBar.visibility = View.VISIBLE
        tvFindCount.text = getString(R.string.find_count, 0, 0)
        etFindQuery.requestFocus()
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
        imm?.showSoftInput(etFindQuery, 0) // explicit: the user opened find
    }

    private fun runFindInPage() {
        val q = etFindQuery.text.toString().trim()
        if (q.isEmpty()) {
            lastFindTotal = 0
            tvFindCount.text = getString(R.string.find_count, 0, 0)
            // Closing the bar (or emptying it) takes the highlights off the page.
            nirvanaView.engine.clearFind()
            nirvanaView.requestRender()
            return
        }
        val total = nirvanaView.engine.findInPage(q, findMatchIndex)
        lastFindTotal = total
        if (total == 0) {
            tvFindCount.text = getString(R.string.find_count, 0, 0)
        } else {
            val dispIdx = (findMatchIndex % total) + 1
            tvFindCount.text = getString(R.string.find_count, dispIdx, total)
        }
        // The highlights change either way (none left when nothing matches).
        nirvanaView.requestRender()
    }

    private fun toggleReaderMode() {
        val tab = currentTab()
        if (tab.isOnHome) {
            notice("Open an article first")
            return
        }
        if (tab.readerModeActive) {
            tab.readerModeActive = false
            reloadCurrentTab()
        } else {
            val readerHtml = nirvanaView.engine.extractReaderHtml()
            if (readerHtml == null) {
                notice("Reader view unavailable for this page")
            } else {
                tab.readerModeActive = true
                nirvanaView.loadHtml(
                    com.nirvana.browser.ui.pages.ReaderStyle.apply(readerHtml, currentPalette(), SiteIcons.hostOf(tab.url)),
                    ""
                )
                notice("Reader view enabled")
            }
        }
    }

    private val backToTop by lazy {
        com.nirvana.browser.ui.chrome.BackToTopButton(this, nirvanaView.parent as FrameLayout) {
            nirvanaView.smoothScrollToTop()
            toolbarScrollBehavior.resetVisible()
        }
    }

    private val notices by lazy {
        com.nirvana.browser.ui.chrome.NoticePill(this, nirvanaView.parent as FrameLayout)
    }

    /** Notes a download for the Downloads sheet (private tabs keep no record). */
    private fun logDownload(offerJson: String, incognito: Boolean, managerId: Long = -1L, contentUri: String = "", size: Long = -1L) {
        if (incognito) return
        val offer = try {
            org.json.JSONObject(offerJson)
        } catch (_: org.json.JSONException) {
            return
        }
        com.nirvana.browser.data.DownloadLog(applicationContext).add(
            com.nirvana.browser.data.DownloadLog.Entry(
                name = offer.optString("filename").ifEmpty { "download" },
                sourceUrl = offer.optString("url"),
                mime = offer.optString("mime"),
                time = System.currentTimeMillis(),
                managerId = managerId,
                contentUri = contentUri,
                size = size
            )
        )
    }

    private fun showDownloadsSheet() {
        com.nirvana.browser.ui.downloads.DownloadsSheet.show(
            this, currentPalette(), com.nirvana.browser.data.DownloadLog(this)
        ) { notice(it) }
    }

    /** A short confirmation in a pill above the bottom bar (instead of a system toast). */
    private fun notice(text: CharSequence, long: Boolean = false, actionLabel: String? = null, onAction: (() -> Unit)? = null) {
        // Something that didn't happen gets an info mark instead of a tick.
        val t = text.toString()
        val problem = listOf("Couldn't", "Unable", "failed", "unavailable", "first", "Wait", "Stopped")
            .any { t.contains(it, ignoreCase = false) }
        notices.show(text, currentPalette(), long, if (problem) R.drawable.ic_info else R.drawable.ic_check,
            actionLabel = actionLabel, onAction = onAction)
    }

    /** A closed normal tab, kept so Undo or Reopen closed tab can bring it back. */
    private class ClosedTab(
        val title: String,
        val url: String,
        val isSearchSerp: Boolean,
        val searchQuery: String,
        val back: List<HistoryStep>,
        val desktopMode: Boolean
    )

    private val closedTabs = kotlin.collections.ArrayDeque<ClosedTab>()

    /** True when [tab] was kept (private tabs and the start page are not). */
    private fun rememberClosed(tab: BrowserTab): Boolean {
        if (tab.isIncognito || tab.isOnHome || tab.url.isEmpty()) return false
        closedTabs.addFirst(ClosedTab(tab.title, tab.url, tab.isSearchSerp, tab.searchQuery, tab.backStack.toList(), tab.desktopMode))
        while (closedTabs.size > 10) closedTabs.removeLast()
        return true
    }

    /** Opens the most recently closed tab again, where it was and with its back history. */
    private fun reopenClosedTab() {
        val c = closedTabs.removeFirstOrNull() ?: return
        createNewTab(false)
        val tab = currentTab()
        tab.desktopMode = c.desktopMode
        if (c.isSearchSerp && c.searchQuery.isNotEmpty()) performSearch(c.searchQuery, recordHistoryStep = false)
        else navigateTo(c.url)
        tab.backStack.addAll(0, c.back)
        notice("Reopened ${c.title.ifBlank { SiteIcons.hostOf(c.url) ?: "tab" }}")
    }

    /** The sheet for a long-pressed link. */
    private fun showLinkActions(linkUrl: String?, linkText: String?, imageUrl: String?) {
        com.nirvana.browser.ui.sheets.LinkActionsSheet.show(this, linkUrl, linkText, imageUrl, currentPalette(),
            object : com.nirvana.browser.ui.sheets.LinkActionsSheet.Callbacks {
                override fun onSaveImage(url: String) {
                    if (!nirvanaView.saveImage(url)) notice("Couldn't save the image")
                }
                override fun onOpenImage(url: String) {
                    if (!pageMayOpen(url)) return
                    createNewTab(currentTab().isIncognito)
                    navigateTo(url)
                }
                override fun onCopyImageAddress(url: String) = copyToClipboard("Image address", url, "Image address copied")
                override fun onOpenInNewTab(url: String) {
                    if (!pageMayOpen(url)) return
                    createNewTab(currentTab().isIncognito)
                    navigateTo(url)
                }
                override fun onOpenInPrivateTab(url: String) {
                    if (!pageMayOpen(url)) return
                    createNewTab(true)
                    navigateTo(url)
                }
                override fun onCopyLink(url: String) = copyToClipboard("Link", url, "Link copied")
                override fun onCopyText(text: String) = copyToClipboard("Link text", text, "Text copied")
                override fun onShareLink(url: String, text: String?) {
                    val send = Intent(Intent.ACTION_SEND).apply {
                        type = "text/plain"
                        if (!text.isNullOrBlank()) putExtra(Intent.EXTRA_SUBJECT, text)
                        putExtra(Intent.EXTRA_TEXT, url)
                    }
                    startActivity(Intent.createChooser(send, "Share link"))
                }
                override fun onAddToStart(url: String, text: String?) {
                    showAddShortcutDialog(text?.take(40) ?: (SiteIcons.hostOf(url) ?: ""), url)
                }
            })
    }

    private fun copyToClipboard(label: String, value: String, toast: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        cm.setPrimaryClip(ClipData.newPlainText(label, value))
        // Android 13+ shows its own confirmation when something is copied.
        if (android.os.Build.VERSION.SDK_INT < 33) notice(toast)
    }

    /** Share sheet: QR code, Copy link, Share to apps. */
    private fun showShareSheet() {
        val tab = currentTab()
        if (tab.isOnHome || tab.url.isEmpty()) {
            notice("Open a webpage to share")
            return
        }
        com.nirvana.browser.ui.sheets.ShareSheet.show(
            this, currentPalette(), if (tab.isSearchSerp) tab.searchQuery else tab.title, tab.url,
            onCopy = { copyToClipboard("Link", tab.url, "Link copied") },
            onShareToApps = { shareCurrentUrl() },
            onAddToHomeScreen = if (androidx.core.content.pm.ShortcutManagerCompat.isRequestPinShortcutSupported(this)) {
                { pinPageToLauncher(tab.title, tab.url) }
            } else null
        )
    }

    /** Asks the launcher to pin an icon that opens [url] here; the launcher shows its own confirm. */
    private fun pinPageToLauncher(title: String, url: String) {
        val label = title.ifBlank { SiteIcons.hostOf(url) ?: "Page" }.take(24)
        val size = Ui.dp(this, 48).coerceAtLeast(96)
        val bmp = android.graphics.Bitmap.createBitmap(size, size, android.graphics.Bitmap.Config.ARGB_8888)
        val canvas = android.graphics.Canvas(bmp)
        val paint = android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG).apply { color = android.graphics.Color.WHITE }
        canvas.drawCircle(size / 2f, size / 2f, size / 2f, paint)
        val icon = SiteIcons.cached(this, url)
            ?: androidx.core.content.ContextCompat.getDrawable(this, R.drawable.ic_globe)?.mutate()?.apply { setTint(currentPalette().accentColor) }
        icon?.let {
            val pad = size / 4
            it.setBounds(pad, pad, size - pad, size - pad)
            it.draw(canvas)
        }
        val intent = Intent(Intent.ACTION_VIEW, android.net.Uri.parse(url)).setClass(this, MainActivity::class.java)
        val info = androidx.core.content.pm.ShortcutInfoCompat.Builder(this, "page-" + url.hashCode())
            .setShortLabel(label)
            .setLongLabel(title.ifBlank { url }.take(60))
            .setIcon(androidx.core.graphics.drawable.IconCompat.createWithBitmap(bmp))
            .setIntent(intent)
            .build()
        val asked = try {
            androidx.core.content.pm.ShortcutManagerCompat.requestPinShortcut(this, info, null)
        } catch (_: IllegalStateException) {
            false
        } catch (_: IllegalArgumentException) {
            false
        }
        if (!asked) notice("Couldn't add it to the home screen")
    }

    private fun shareCurrentUrl() {
        val tab = currentTab()
        if (tab.isOnHome || tab.url.isEmpty()) {
            notice("Open a webpage to share")
            return
        }
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        cm.setPrimaryClip(ClipData.newPlainText("URL", tab.url))
        val shareIntent = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_SUBJECT, tab.title)
            putExtra(Intent.EXTRA_TEXT, tab.url)
        }
        startActivity(Intent.createChooser(shareIntent, "Share link (copied to clipboard)"))
    }

    private fun showSiteSecurityDialog() {
        val tab = currentTab()
        val metrics = if (!tab.isOnHome) nirvanaView.engine.getFrameMetrics() else null
        PageDialogs.showSiteSecurity(
            activity = this,
            tab = tab,
            jsEnabled = prefs.jsEnabled,
            palette = currentPalette(),
            metrics = metrics,
            onOpenShield = { showShieldDialog() }
        )
    }

    private fun showShieldDialog() {
        PageDialogs.showShieldStatus(
            activity = this,
            adBlockEnabled = nirvanaView.engine.isAdBlockEnabled(),
            blockedCount = nirvanaView.engine.getBlockedRequestsCount(),
            palette = currentPalette(),
            onToggleAdBlock = { next ->
                prefs.adBlockEnabled = next
                forEachTabEngine { it.setAdBlockEnabled(next) }
                updateShieldBadge()
                applyThemeStyling()
            },
            onResetCount = {
                nirvanaView.engine.resetBlockedCount()
                updateShieldBadge()
            }
        )
    }

    /**
     * The page shown when a site can't be loaded: a card in the app's own theme with an
     * illustration, a plain-words reason picked from the error, the address and a Try again
     * button. The raw error stays available under "Details".
     */
    private fun buildErrorPageHtml(url: String, errorMsg: String): String {
        fun esc(v: String) = v.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("\"", "&quot;")
        fun hex(c: Int) = String.format(java.util.Locale.ROOT, "#%06X", c and 0xFFFFFF)
        val p = currentPalette()
        val (title, advice) = ErrorPageCopy.describe(errorMsg)
        val host = SiteIcons.hostOf(url) ?: url
        val bg = hex(p.backdropBase)
        val card = hex(p.surfaceBg)
        val text = hex(p.primaryText)
        val sub = hex(p.secondaryText)
        val line = hex(p.borderColor)
        val accent = hex(p.accentColor)
        val accent2 = hex(Ui.accentEnd(p))
        val soft = hex(p.accentSoftBg)
        val onAccent = hex(p.onAccent)
        return """
            <!DOCTYPE html>
            <html>
            <head>
            <meta name="viewport" content="width=device-width, initial-scale=1">
            <title>${esc(title)}</title>
            <style>
              body { margin:0; background:$bg; color:$text; font-family:sans-serif; }
              .wrap { padding:56px 22px 40px; }
              .art { width:112px; height:112px; margin:0 auto 22px; border-radius:56px; background:$soft; display:flex; align-items:center; justify-content:center; }
              h1 { font-size:24px; line-height:30px; margin:0 0 10px; text-align:center; font-weight:700; }
              .advice { font-size:15px; line-height:22px; color:$sub; text-align:center; margin:0 0 24px; }
              .card { background:$card; border:1px solid $line; border-radius:20px; padding:16px 18px; }
              .host { font-size:15px; font-weight:600; margin:0 0 4px; }
              .url { font-size:13px; color:$sub; word-break:break-all; margin:0; }
              .btn { display:block; margin:22px 0 0; padding:15px 0; border-radius:26px; text-align:center; font-size:16px; font-weight:600; color:$onAccent; text-decoration:none; background:linear-gradient(90deg, $accent, $accent2); }
              .detail { font-size:12px; color:$sub; margin:18px 4px 0; line-height:18px; }
            </style>
            </head>
            <body>
            <div class="wrap">
              <div class="art">
                <svg width="56" height="56" viewBox="0 0 24 24" fill="none" stroke="$accent" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M2 8.8a15 15 0 0 1 20 0"/><path d="M5 12.6a10 10 0 0 1 14 0"/><path d="M8.5 16.4a5 5 0 0 1 7 0"/><circle cx="12" cy="20" r="0.9" fill="$accent"/><path d="M3 3l18 18"/>
                </svg>
              </div>
              <h1>${esc(title)}</h1>
              <p class="advice">${esc(advice)}</p>
              <div class="card">
                <p class="host">${esc(host)}</p>
                <p class="url">${esc(url)}</p>
              </div>
              <a class="btn" href="${esc(url)}">Try again</a>
              <p class="detail">Details: ${esc(errorMsg)}</p>
            </div>
            </body>
            </html>
        """.trimIndent()
    }

    private fun handleIncomingIntent(intent: Intent) {
        if (intent.action == Intent.ACTION_VIEW) {
            intent.data?.let { navigateTo(it.toString()) }
        }
    }

    private fun hideKeyboard() {
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
        imm?.hideSoftInputFromWindow(etUrl.windowToken, 0)
    }
}
