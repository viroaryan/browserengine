package com.nirvana.browser.engine

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Rect
import android.util.AttributeSet
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.widget.OverScroller
import java.net.URL
import java.nio.ByteBuffer
import androidx.core.graphics.createBitmap
import androidx.core.graphics.scale

/**
 * Custom Android SurfaceView hosting the Sovereign Rust Nirvana Browser Engine.
 * Supports high-DPI scaling, logical-unit smooth panning & fling inertia, IME text input, and link navigation.
 */
class NirvanaView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null,
    defStyleAttr: Int = 0
) : SurfaceView(context, attrs, defStyleAttr), SurfaceHolder.Callback {

    fun interface OnLinkClickListener {
        fun onLinkClick(url: String)
    }

    companion object {
        private const val PAGE_DRAG_NONE = 0
        private const val PAGE_DRAG_IGNORED = 1
        private const val PAGE_DRAG_TRACKING = 2
        private const val RENDER_SCALE = 1.0f

        // The Vulkan swapchain re-uploaded the whole CPU frame as a new texture every
        // scroll frame (~20 ms on the vivo test phone). Copying the frame straight into
        // the window buffer (`presentToSurface`) is one memcpy; full repaints still use
        // the GPU offscreen when it is available.
        private const val USE_VULKAN_SURFACE = false
        /** Room for a fling in each direction, in view px; the engine stops at the ends. */
        private const val FLING_RANGE = 1_000_000
        private const val EMPTY_LAYERS = "{\"layers\":[]}"
    }

    private val engineLock = Any()
    private var _engine: NirvanaEngine? = null
    private var activeTabId: Long = 0L
    @Volatile
    private var hasLoadedContent: Boolean = false

    /** Multiplier on display density (controlled by Settings -> Text & Display Zoom). */
    var userZoomFactor: Float = 1.0f
        set(value) {
            field = value.coerceIn(0.5f, 2.5f)
            synchronized(engineLock) {
                val eng = _engine ?: return
                eng.setScale(resources.displayMetrics.density * field * RENDER_SCALE)
                drawFrameLocked(eng)
            }
        }

    /** Exposes the engine handle of the active tab, creating the session tab on demand. */
    val engine: NirvanaEngine
        get() = synchronized(engineLock) { ensureEngineLocked() }

    /** Tab id currently blitted into this surface (`0` before the first tab). */
    val activeTab: Long
        get() = synchronized(engineLock) { activeTabId }

    private fun viewportWidth(): Int = (width.coerceAtLeast(1080) * RENDER_SCALE).toInt().coerceAtLeast(1)

    private fun viewportHeight(): Int = (height.coerceAtLeast(1920) * RENDER_SCALE).toInt().coerceAtLeast(1)

    private fun currentScale(): Float = resources.displayMetrics.density * userZoomFactor * RENDER_SCALE

    private fun ensureEngineLocked(): NirvanaEngine {
        val existing = _engine
        if (existing != null && !existing.isClosed && activeTabId != 0L &&
            existing.tabId == activeTabId
        ) {
            return existing
        }
        existing?.close()
        if (activeTabId == 0L) {
            activeTabId = nativeTabCreate(viewportWidth(), viewportHeight(), false)
        }
        val fresh = NirvanaEngine.attachToTab(activeTabId)
        fresh.setScale(currentScale())
        _engine = fresh
        return fresh
    }

    private fun attachTabLocked(tabId: Long) {
        if (vulkanSurfaceAttached) {
            _engine?.detachVulkanSurface()
            vulkanSurfaceAttached = false
        }
        _engine?.close()
        _engine = null
        activeTabId = tabId
        if (tabId != 0L) {
            val fresh = NirvanaEngine.attachToTab(tabId)
            fresh.setScale(currentScale())
            if (USE_VULKAN_SURFACE && surfaceReady && holder.surface.isValid && width > 0 && height > 0) {
                vulkanSurfaceAttached = fresh.attachVulkanSurface(holder.surface, width, height)
            }
            _engine = fresh
        }
    }

    /**
     * Creates a tab with its own native engine and selects it.
     * Returns the new tab id, which is also the engine handle for every JNI call.
     */
    fun createTab(isPrivate: Boolean): Long = synchronized(engineLock) {
        val id = nativeTabCreate(viewportWidth(), viewportHeight(), isPrivate)
        attachTabLocked(id)
        nativeTabSelect(id)
        _engine?.let { eng ->
            eng.render()
            drawFrameLocked(eng)
        }
        id
    }

    /** Returns the active tab id, creating a normal tab when the session is still empty. */
    fun ensureSessionTab(): Long = synchronized(engineLock) {
        if (activeTabId == 0L) createTab(false) else activeTabId
    }

    /**
     * Switches the surface to an existing tab without reloading it and releases the
     * framebuffers of the other tabs. Returns true when the tab must be restored first.
     */
    fun selectTab(tabId: Long): Boolean = synchronized(engineLock) {
        if (tabId == 0L) return false
        attachTabLocked(tabId)
        nativeTabSelect(tabId)
    }

    /** Rebuilds an evicted tab's engine. Returns true when the tab still needs a reload. */
    fun restoreTab(tabId: Long): Boolean = synchronized(engineLock) { nativeTabRestore(tabId) }

    /**
     * Attaches a temporary handle to a tab without selecting or painting it.
     * Close the handle when done; the tab itself stays alive.
     */
    fun engineForTab(tabId: Long): NirvanaEngine = NirvanaEngine.attachToTab(tabId)

    /** Closes a tab and returns the new active tab id (`0` when none is left). */
    fun closeTab(tabId: Long): Long = synchronized(engineLock) {
        val newActive = nativeTabClose(tabId)
        if (activeTabId == tabId) attachTabLocked(newActive)
        newActive
    }

    /** Closes every tab and drops the surface handle. */
    fun closeAllTabs() = synchronized(engineLock) {
        nativeTabCloseAll()
        _engine?.close()
        _engine = null
        activeTabId = 0L
    }

    /** Number of open native tabs. */
    fun tabCount(): Int = synchronized(engineLock) { nativeTabCount() }

    /** Serialized session manifest, `{"active":id,"tabs":[...]}`. */
    fun tabListJson(): String? = nativeTabList()

    /** Marks a tab private. Returns true when it has to be re-navigated. */
    fun setTabPrivate(tabId: Long, isPrivate: Boolean): Boolean =
        nativeTabSetPrivate(tabId, isPrivate)

    /** Clears cookies, storage, and cached images of a single tab. */
    fun clearTabData(tabId: Long) = nativeTabClearData(tabId)

    private var pixelBitmap: Bitmap? = null
    private var directPixelBuffer: ByteBuffer? = null
    private val bitmapPaint = android.graphics.Paint(android.graphics.Paint.FILTER_BITMAP_FLAG)
    private var vulkanSurfaceAttached: Boolean = false
    private var currentHtml: String = "<html><body></body></html>"
    private var currentCss: String = ""

    var onLinkClickListener: ((String) -> Unit)? = null

    /** A tapped link for another app (`tel:`, `mailto:`, `intent:`...); see [AppLinks]. */
    var onAppLinkListener: ((String) -> Unit)? = null

    /** A URL the page opened with `window.open` during a tap: the app opens it in a new tab. */
    var onNewTabListener: ((String) -> Unit)? = null

    /**
     * A file the page asked to save (`<a download>`, an Export button): the offer's JSON,
     * the file's bytes for a `blob:`/`data:` file (else null: download the address), and
     * the page's cookies for the address.
     */
    var onDownloadListener: ((String, ByteArray?, String?) -> Unit)? = null

    /**
     * Pull-to-refresh: how far the page has been pulled down past its top, in view pixels
     * (with resistance applied). `done` is true once, when the finger lifts (distance is 0
     * when the gesture was cancelled). Called on the UI thread.
     */
    var onPullListener: ((distancePx: Float, done: Boolean) -> Unit)? = null
    private var pullPx = 0f

    /** A long press on a link or a picture: the link's resolved address and text, and the picture's address (called on the UI thread). */
    var onLinkLongPressListener: ((url: String?, text: String?, image: String?) -> Unit)? = null

    /** "Save image" from the long-press sheet: the picture goes to Downloads. */
    fun saveImage(address: String): Boolean {
        val offered = synchronized(engineLock) { _engine?.saveImage(address) == true }
        // The timer loop hands the offer to [onDownloadListener].
        if (offered) nudgeLoop()
        return offered
    }

    /** Where the page is scrolled now (kept in the tab history so back returns there). */
    val pageScrollX: Float get() = cachedScrollX

    /** Back or forward: the next page that loads opens at this place. */
    fun restoreScrollOnNextLoad(x: Float, y: Float) {
        synchronized(engineLock) { _engine?.restoreScrollOnNextLoad(x, y) }
    }

    /** "Web search" on selected text: the app searches for it. */
    var onWebSearchListener: ((String) -> Unit)? = null

    /** The handles and toolbar of a text selection made with a long press. */
    private val selectionUi by lazy {
        TextSelectionUi(this, object : TextSelectionUi.Actions {
            override fun dragHandle(start: Boolean, x: Float, y: Float): String? = synchronized(engineLock) {
                val eng = _engine ?: return null
                eng.dragSelectionHandle(start, x * RENDER_SCALE, y * RENDER_SCALE)
                drawFrameLocked(eng)
                eng.selectionHandles()
            }

            override fun selectedText(): String? = synchronized(engineLock) { _engine?.selectedText() }

            override fun selectAll(): String? = synchronized(engineLock) {
                val eng = _engine ?: return null
                eng.selectAllText()
                drawFrameLocked(eng)
                eng.selectionHandles()
            }

            override fun clear() {
                synchronized(engineLock) {
                    val eng = _engine ?: return
                    eng.clearTextSelection()
                    drawFrameLocked(eng)
                }
            }

            override fun webSearch(text: String) {
                onWebSearchListener?.invoke(text)
            }
        })
    }
    private var selectionScrollX = Float.NaN
    private var selectionScrollY = Float.NaN

    /** Cut, Copy, Paste and Select all over a text field after a long press. */
    private val fieldMenu by lazy {
        FieldEditMenu(this, object : FieldEditMenu.Actions {
            override fun selectedText(): String? = synchronized(engineLock) { _engine?.fieldSelectedText() }

            override fun cut(): String? = fieldEdit { it.fieldCut() }

            override fun paste(text: String) {
                fieldEdit { it.fieldPaste(text) }
            }

            override fun selectAll(): String? = fieldEdit { it.fieldSelectAll() }
        })
    }

    /** Runs an edit on the focused field, draws it and tells the keyboard the text changed. */
    private fun <T> fieldEdit(edit: (NirvanaEngine) -> T): T? {
        val out = synchronized(engineLock) {
            val eng = _engine ?: return null
            val r = edit(eng)
            drawFrameLocked(eng)
            r
        }
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? android.view.inputmethod.InputMethodManager
        imm?.restartInput(this)
        refreshDatalist()
        return out
    }
    /**
     * Called with the page's file chooser request (JSON: accept, multiple, capture) when
     * a tap asks for files. The app answers once with [deliverChosenFiles].
     */
    var onFileChooserListener: ((String) -> Unit)? = null

    /**
     * Copies what the page put on the clipboard to the device clipboard, and opens the
     * share sheet for a `navigator.share()` request. Call with [engineLock] held.
     */
    /**
     * Called when the page enters (true) or leaves (false) fullscreen, so the app can hide
     * or show its bars and toolbar.
     */
    var onFullscreenListener: ((Boolean) -> Unit)? = null

    /** Called when the page calls `window.close()`. */
    var onWindowCloseListener: (() -> Unit)? = null

    /** The page changed its URL in place (history.pushState, a #fragment): the new URL. */
    var onUrlChangeListener: ((String) -> Unit)? = null

    /** Called when the page asks to print (`window.print()` after a tap). */
    var onPrintListener: (() -> Unit)? = null

    /** Called with the orientation a fullscreen page locked to ("" to unlock). */
    var onOrientationLockListener: ((String) -> Unit)? = null

    /** Whether the page is showing an element fullscreen. */
    var pageFullscreen = false
        private set

    /** Leaves page fullscreen (for Back). Returns whether the page was fullscreen. */
    /**
     * Steps [delta] entries through the page's own history (a single-page app's routes);
     * false when the page has no such entry.
     */
    fun historyStep(delta: Int): Boolean {
        val moved = synchronized(engineLock) {
            val eng = _engine ?: return false
            val m = eng.historyStep(delta)
            if (m) {
                deliverPageHandoffs(eng)
                drawFrameLocked(eng)
            }
            m
        }
        nudgeLoop()
        return moved
    }

    fun exitPageFullscreen(): Boolean {
        val left = synchronized(engineLock) {
            val eng = _engine ?: return false
            val l = eng.exitFullscreen()
            if (l) {
                deliverPageHandoffs(eng)
                drawFrameLocked(eng)
            }
            l
        }
        nudgeLoop()
        return left
    }

    private fun deliverPageHandoffs(eng: NirvanaEngine) {
        when (eng.takeFullscreenChange()) {
            1 -> post { pageFullscreen = true; onFullscreenListener?.invoke(true) }
            0 -> post { pageFullscreen = false; onFullscreenListener?.invoke(false) }
        }
        eng.takeOrientationRequest()?.let { o -> post { onOrientationLockListener?.invoke(o) } }
        if (eng.takePrintRequest()) post { onPrintListener?.invoke() }
        // A screen wake lock keeps the display on while the page holds it.
        when (eng.takeWakeLockChange()) {
            1 -> post { keepScreenOn = true }
            0 -> post { keepScreenOn = false }
        }
        if (eng.takeCloseRequest()) post { onWindowCloseListener?.invoke() }
        eng.takeUrlChange()?.let { url -> post { onUrlChangeListener?.invoke(url) } }
        eng.takeClipboardWrite()?.let { text ->
            post {
                val cm = context.getSystemService(android.content.Context.CLIPBOARD_SERVICE) as? android.content.ClipboardManager
                cm?.setPrimaryClip(android.content.ClipData.newPlainText("Copied text", text))
            }
        }
        eng.takeShareRequest()?.let { json ->
            post { openShareSheet(json) }
        }
    }

    private fun openShareSheet(json: String) {
        val req = runCatching { org.json.JSONObject(json) }.getOrNull() ?: return
        val title = req.optString("title")
        val body = listOf(req.optString("text"), req.optString("url")).filter { it.isNotEmpty() }.joinToString("\n")
        val send = android.content.Intent(android.content.Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(android.content.Intent.EXTRA_TEXT, body)
            if (title.isNotEmpty()) putExtra(android.content.Intent.EXTRA_SUBJECT, title)
        }
        val chooser = android.content.Intent.createChooser(send, title.ifEmpty { null })
        if (context !is android.app.Activity) chooser.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { context.startActivity(chooser) }
    }

    /** A file the user picked for the page: display name, MIME type, last-modified ms, bytes. */
    class ChosenFile(val name: String, val mime: String, val lastModifiedMs: Double, val bytes: ByteArray)

    /** Hands the picked files to the page (null when the chooser was cancelled). */
    fun deliverChosenFiles(files: List<ChosenFile>?) {
        synchronized(engineLock) {
            val eng = _engine ?: return
            files?.forEach { eng.addChosenFile(it.name, it.mime, it.lastModifiedMs, it.bytes) }
            eng.finishFileChoice(files.isNullOrEmpty())
            drawFrameLocked(eng)
        }
        nudgeLoop()
    }
    /**
     * Called with (media address, page address, media info JSON) when the user taps a
     * `<video>` or an `<audio controls>` bar. The address is `mse:<id>` for media fed
     * by Media Source Extensions, a `blob:` URL the player materializes through the
     * page, or the media's own http(s) address.
     */
    var onMediaClickListener: ((String, String?, String?) -> Unit)? = null
    /** Called on user touch scrolls (`dy > 0` when scrolling down the page). */
    var onScrollDeltaListener: ((dyPx: Float) -> Unit)? = null
    /**
     * Called on the main thread with (tab id, requests JSON) when the page asks for a
     * permission or shows, replaces or closes a notification. See
     * [SitePermissionsBridge.takeSiteRequests] for the JSON.
     */
    var onSiteRequestsListener: ((tabId: Long, json: String) -> Unit)? = null
    /**
     * Called with (watch page address, info JSON) when the user taps a video embed
     * (a YouTube, Vimeo, Spotify ... iframe). Without a listener the tab opens the page.
     */
    var onEmbedClickListener: ((String, String?) -> Unit)? = null
    /**
     * Called on the main thread with the page's on-screen `<video>` elements
     * ([NirvanaEngine.videoLayers] JSON) whenever they may have moved or changed, so the app
     * can play them inline. Called with `{"layers":[]}` once when none are left.
     */
    var onVideoLayersListener: ((json: String) -> Unit)? = null
    /** Surface pixels (the engine's coordinates) to view pixels. */
    val surfaceToViewScale: Float get() = 1f / RENDER_SCALE
    private var lastVideoLayers = ""
    /**
     * Called on the main thread with the page's scroll (CSS pixels) each time a frame is drawn
     * at a new scroll, so views laid over the page (inline videos) move with it frame by frame.
     */
    var onPageScrolledListener: ((scrollX: Float, scrollY: Float) -> Unit)? = null
    private var lastPostedScrollX = Float.NaN
    private var lastPostedScrollY = Float.NaN
    /** Address of the page the last video layers came from. */
    @Volatile
    var videoLayersPageUrl: String? = null
        private set
    private val networkExecutor = java.util.concurrent.Executors.newSingleThreadExecutor { r ->
        Thread(null, r, "NirvanaNet", 4L * 1024L * 1024L)
    }
    private val renderExecutor = java.util.concurrent.Executors.newSingleThreadExecutor { r ->
        Thread(null, r, "NirvanaRender", 8L * 1024L * 1024L).apply { priority = Thread.MAX_PRIORITY - 1 }
    }
    private var activeNavigationFuture: java.util.concurrent.Future<*>? = null

    // ---- Page event loop ---------------------------------------------------------------
    // After load the page's timers, fetch/XHR callbacks and media events still need to run:
    // this loop steps them, fast while the page is busy and slower once it's idle.
    private val loopExecutor = java.util.concurrent.Executors.newSingleThreadScheduledExecutor { r ->
        Thread(null, r, "NirvanaLoop", 8L * 1024L * 1024L)
    }
    @Volatile
    private var pageVisible = true
    @Volatile
    private var lastScrollActivityNs = 0L
    private var lastLoopNs = 0L
    private var idleTicks = 0

    private fun scheduleLoop(delayMs: Long) {
        try {
            loopExecutor.schedule({ loopTick() }, delayMs, java.util.concurrent.TimeUnit.MILLISECONDS)
        } catch (_: java.util.concurrent.RejectedExecutionException) {
        }
    }

    private fun loopTick() {
        // Yield engineLock completely during active finger scroll or fling inertia so
        // touch frames never stall behind JS timer ticks.
        val now = System.nanoTime()
        if (scrollRenderQueued.get() || (now - lastScrollActivityNs) < 120_000_000L) {
            scheduleLoop(50L)
            return
        }
        val dt = if (lastLoopNs == 0L) 33L else ((now - lastLoopNs) / 1_000_000L).coerceIn(1L, 1000L)
        lastLoopNs = now
        var changed = 0
        var animating = false
        var activeDelayMs = 33L
        try {
            if (pageVisible) {
                synchronized(engineLock) {
                    val eng = _engine
                    if (eng != null && surfaceReady) {
                        changed = eng.stepTimers(dt)
                        // A page that sends itself elsewhere (redirect pages, consent and
                        // challenge pages) is followed like a tapped link.
                        eng.takeScriptNavigation()?.let { url ->
                            post { onLinkClickListener?.invoke(url) }
                        }
                        for (url in eng.takeNewTabRequests()) {
                            post { onNewTabListener?.invoke(url) }
                        }
                        while (true) {
                            val offer = eng.takeScriptDownload() ?: break
                            val bytes = eng.takeScriptDownloadBytes()
                            val url = runCatching { org.json.JSONObject(offer).optString("url") }.getOrDefault("")
                            val cookie = if (bytes == null && url.isNotEmpty()) eng.cookieHeader(url) else null
                            post { onDownloadListener?.invoke(offer, bytes, cookie) }
                        }
                        deliverPageHandoffs(eng)
                        // GIFs / APNGs / animated WebPs on the page advance on their own clock;
                        // CSS spinners are coalesced inside nativeAdvanceAnimations to avoid
                        // redundant full-frame redraws on every tick.
                        animating = eng.hasActiveAnimations()
                        if (animating && eng.advanceAnimations()) {
                            changed += 1
                        }
                        if (changed > 0) drawFrameLocked(eng)
                        activeDelayMs = eng.recommendedLoopDelayMs().coerceIn(16L, 250L)
                    }
                    if (eng != null && surfaceReady && (changed > 0 || lastVideoLayers != EMPTY_LAYERS) && onVideoLayersListener != null) {
                        val layers = eng.videoLayers() ?: EMPTY_LAYERS
                        if (layers != lastVideoLayers) {
                            lastVideoLayers = layers
                            videoLayersPageUrl = eng.currentUrl
                            post { onVideoLayersListener?.invoke(layers) }
                        }
                    }
                    if (eng != null && activeTabId != 0L && onSiteRequestsListener != null) {
                        val tabId = activeTabId
                        SitePermissionsBridge.takeSiteRequests(tabId)?.let { json ->
                            post { onSiteRequestsListener?.invoke(tabId, json) }
                        }
                    }
                }
            } else if (lastVideoLayers != EMPTY_LAYERS && onVideoLayersListener != null) {
                // Hidden (another screen, the app in the background): stop inline videos.
                lastVideoLayers = EMPTY_LAYERS
                post { onVideoLayersListener?.invoke(EMPTY_LAYERS) }
            }
        } catch (e: Exception) {
            android.util.Log.w("NirvanaView", "event loop step failed", e)
        }
        idleTicks = if (changed > 0 || animating) 0 else idleTicks + 1
        scheduleLoop(
            when {
                animating || changed > 0 -> activeDelayMs
                idleTicks < 30 -> 33L
                idleTicks < 120 -> 100L
                else -> 250L
            }
        )
    }

    /** Wakes the event loop to its fast rate (after a tap, scroll or navigation). */
    private fun nudgeLoop() {
        idleTicks = 0
    }

    override fun onWindowVisibilityChanged(visibility: Int) {
        super.onWindowVisibilityChanged(visibility)
        pageVisible = visibility == android.view.View.VISIBLE
    }

    override fun onVisibilityChanged(changedView: android.view.View, visibility: Int) {
        super.onVisibilityChanged(changedView, visibility)
        // The page hidden behind the start page or another screen: pause its loop, which
        // also stops its inline videos.
        pageVisible = isShown
        if (pageVisible) nudgeLoop()
    }

    /** Runs [block] on the event-loop thread, holding the engine lock. */
    fun runOnEngine(block: () -> Unit) {
        try {
            loopExecutor.execute {
                synchronized(engineLock) {
                    try {
                        block()
                    } catch (e: Exception) {
                        android.util.Log.w("NirvanaView", "engine task failed", e)
                    }
                }
                nudgeLoop()
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
        }
    }

    /** Runs [script] in the page on the event-loop thread (results are ignored). */
    fun runScript(script: String) {
        try {
            loopExecutor.execute {
                synchronized(engineLock) {
                    val eng = _engine ?: return@synchronized
                    try {
                        eng.evaluateJs(script)
                    } catch (_: Exception) {
                    }
                }
                nudgeLoop()
            }
        } catch (_: java.util.concurrent.RejectedExecutionException) {
        }
    }

    /** The `Cookie` header the page's session sends to [url] (null when none). */
    fun cookieHeader(url: String): String? = synchronized(engineLock) {
        try {
            _engine?.cookieHeader(url)
        } catch (_: Exception) {
            null
        }
    }
    @Volatile
    private var surfaceReady: Boolean = false
    private val scrollRenderQueued = java.util.concurrent.atomic.AtomicBoolean(false)
    private val scrollTargetLock = Any()
    /** The fling's position at its last frame, to turn it into deltas. */
    private var flingLastX: Int = 0
    private var flingLastY: Int = 0
    private var pendingScrollDeltaX: Float = 0f
    private var pendingScrollDeltaY: Float = 0f
    private var hasPendingAbsScroll: Boolean = false
    private var pendingAbsScrollX: Float = 0f
    private var pendingAbsScrollY: Float = 0f
    private var hasPendingBeginGesture: Boolean = false
    private var pendingBeginGestureX: Float = 0f
    private var pendingBeginGestureY: Float = 0f
    @Volatile
    private var cachedScrollX: Float = 0f
    @Volatile
    private var cachedScrollY: Float = 0f
    @Volatile
    private var cachedMaxScrollX: Float = 0f
    @Volatile
    private var cachedMaxScrollY: Float = 0f
    // Chrome-style dominant-axis gesture lock: 0 = undecided, 1 = vertical, 2 = horizontal
    private var gestureAxisLock: Int = 0
    /** Whether the page follows the current drag: [PAGE_DRAG_NONE] (not asked yet),
     *  [PAGE_DRAG_IGNORED] (it doesn't listen) or [PAGE_DRAG_TRACKING]. */
    private var pageDrag: Int = PAGE_DRAG_NONE
    /** The page cancelled the drag's touch events or its touch-action forbids panning. */
    private var pageOwnsGesture = false
    private var gestureAccumX: Float = 0f
    private var gestureAccumY: Float = 0f

    private val scroller: OverScroller = OverScroller(context)
    private val gestureDetector: GestureDetector

    /** The focused field's `<datalist>` suggestions, under the field while typing. */
    private val datalistPopup by lazy {
        DatalistPopup(this) { value ->
            synchronized(engineLock) {
                val eng = _engine ?: return@DatalistPopup
                if (eng.chooseDatalistSuggestion(value)) drawFrameLocked(eng)
            }
            nudgeLoop()
        }
    }

    /** Shows, updates or hides the focused field's suggestions after an edit or a tap. */
    private fun refreshDatalist() {
        val (json, bounds) = synchronized(engineLock) {
            val eng = _engine ?: return
            Pair(eng.datalistSuggestions, eng.focusedBounds)
        }
        post { datalistPopup.update(json, bounds) }
    }

    private fun viewToLogicalScale(): Float = (resources.displayMetrics.density * userZoomFactor * cachedPinch).coerceAtLeast(1f)

    /** The page's pinch zoom, and whether a double tap zooms it (desktop pages). */
    @Volatile private var cachedPinch = 1f
    @Volatile private var cachedDoubleTapZooms = false
    private var pinching = false

    private val scaleDetector by lazy {
        android.view.ScaleGestureDetector(context, object : android.view.ScaleGestureDetector.SimpleOnScaleGestureListener() {
            override fun onScaleBegin(d: android.view.ScaleGestureDetector): Boolean {
                val began = synchronized(engineLock) {
                    _engine?.beginPinch(d.focusX * RENDER_SCALE, d.focusY * RENDER_SCALE, d.currentSpan * RENDER_SCALE) == true
                }
                if (began) {
                    pinching = true
                    scroller.abortAnimation()
                    removeCallbacks(flingRunnable)
                    if (selectionUi.isActive) selectionUi.dismiss()
                }
                return began
            }

            override fun onScale(d: android.view.ScaleGestureDetector): Boolean {
                synchronized(engineLock) {
                    val eng = _engine ?: return false
                    cachedPinch = eng.updatePinch(d.focusX * RENDER_SCALE, d.focusY * RENDER_SCALE, d.currentSpan * RENDER_SCALE)
                    cachedScrollX = eng.scrollX
                    cachedScrollY = eng.scrollY
                    cachedMaxScrollX = eng.maxScrollX
                    cachedMaxScrollY = eng.maxScrollY
                    drawFrameLocked(eng)
                }
                return true
            }

            override fun onScaleEnd(d: android.view.ScaleGestureDetector) {
                synchronized(engineLock) { _engine?.endPinch() }
            }
        })
    }

    private fun scheduleScrollRender() {
        if (!scrollRenderQueued.compareAndSet(false, true)) return
        renderExecutor.submit {
            while (true) {
                var absMode: Boolean
                var tx: Float
                var ty: Float
                var beginGesture: Boolean
                var bx: Float
                var by: Float
                synchronized(scrollTargetLock) {
                    beginGesture = hasPendingBeginGesture
                    bx = pendingBeginGestureX
                    by = pendingBeginGestureY
                    hasPendingBeginGesture = false
                    absMode = hasPendingAbsScroll
                    if (absMode) {
                        tx = pendingAbsScrollX
                        ty = pendingAbsScrollY
                        hasPendingAbsScroll = false
                        pendingScrollDeltaX = 0f
                        pendingScrollDeltaY = 0f
                    } else {
                        tx = pendingScrollDeltaX
                        ty = pendingScrollDeltaY
                        pendingScrollDeltaX = 0f
                        pendingScrollDeltaY = 0f
                    }
                }
                if (beginGesture || absMode || kotlin.math.abs(tx) > 0.01f || kotlin.math.abs(ty) > 0.01f) {
                    val tWait = android.os.SystemClock.elapsedRealtimeNanos()
                    synchronized(engineLock) {
                        perfLockWaitNs += android.os.SystemClock.elapsedRealtimeNanos() - tWait
                        val eng = _engine
                        if (eng != null && surfaceReady) {
                            if (beginGesture) {
                                eng.beginScrollGesture(bx, by)
                            }
                            if (absMode) {
                                eng.scrollTo(tx, ty)
                                cachedScrollX = eng.scrollX
                                cachedScrollY = eng.scrollY
                                cachedMaxScrollX = eng.maxScrollX
                                cachedMaxScrollY = eng.maxScrollY
                                drawFrameLocked(eng)
                            } else if (kotlin.math.abs(tx) > 0.01f || kotlin.math.abs(ty) > 0.01f) {
                                val t0 = android.os.SystemClock.elapsedRealtimeNanos()
                                eng.scrollBy(tx, ty)
                                perfEngineNs += android.os.SystemClock.elapsedRealtimeNanos() - t0
                                cachedScrollX = eng.scrollX
                                cachedScrollY = eng.scrollY
                                cachedMaxScrollX = eng.maxScrollX
                                cachedMaxScrollY = eng.maxScrollY
                                drawFrameLocked(eng)
                                recordScrollFrame((android.os.SystemClock.elapsedRealtimeNanos() - t0) / 1_000_000f)
                            }
                        }
                    }
                }
                val more = synchronized(scrollTargetLock) {
                    if (hasPendingAbsScroll || kotlin.math.abs(pendingScrollDeltaX) > 0.01f || kotlin.math.abs(pendingScrollDeltaY) > 0.01f) {
                        true
                    } else {
                        scrollRenderQueued.set(false)
                        false
                    }
                }
                if (!more) break
            }
        }
    }

    // Scroll frame timing, logged as one "NirvanaPerf" line per second of scrolling
    // (read by scripts/phone_survey.py and handy with `adb logcat -s NirvanaPerf`).
    private var perfFrames = 0
    private var perfTotalMs = 0f
    private var perfMaxMs = 0f
    private var perfSlow = 0
    private var perfWindowStart = 0L
    // Where scroll frame time goes: waiting for the engine lock, the engine's scroll and
    // raster, copying pixels out, and drawing them to the surface.
    private var perfLockWaitNs = 0L
    private var perfEngineNs = 0L
    private var perfCopyNs = 0L
    private var perfPresentNs = 0L

    private fun recordScrollFrame(ms: Float) {
        val now = android.os.SystemClock.elapsedRealtime()
        if (perfFrames == 0) perfWindowStart = now
        perfFrames++
        perfTotalMs += ms
        if (ms > perfMaxMs) perfMaxMs = ms
        if (ms > 16.7f) perfSlow++
        if (now - perfWindowStart >= 1000) {
            DiagLog.i(
                "NirvanaPerf",
                "scroll frames=$perfFrames avg=${"%.1f".format(perfTotalMs / perfFrames)}ms max=${"%.1f".format(perfMaxMs)}ms slow=$perfSlow" +
                    " | per frame: lock=${"%.1f".format(perfLockWaitNs / 1e6 / perfFrames)} engine=${"%.1f".format(perfEngineNs / 1e6 / perfFrames)}" +
                    " copy=${"%.1f".format(perfCopyNs / 1e6 / perfFrames)} present=${"%.1f".format(perfPresentNs / 1e6 / perfFrames)}ms"
            )
            perfLockWaitNs = 0; perfEngineNs = 0; perfCopyNs = 0; perfPresentNs = 0
            perfFrames = 0; perfTotalMs = 0f; perfMaxMs = 0f; perfSlow = 0
        }
    }

    private val flingRunnable = object : Runnable {
        override fun run() {
            if (scroller.computeScrollOffset()) {
                val s = viewToLogicalScale()
                val dxPx = scroller.currX - flingLastX
                val dyPx = scroller.currY - flingLastY
                flingLastX = scroller.currX
                flingLastY = scroller.currY
                synchronized(scrollTargetLock) {
                    hasPendingAbsScroll = false
                    pendingScrollDeltaX += dxPx / s
                    pendingScrollDeltaY += dyPx / s
                }
                lastScrollActivityNs = System.nanoTime()
                scheduleScrollRender()
                postOnAnimation(this)
            }
        }
    }

    init {
        // Pages are committed on the network thread: compile the page script environment
        // there now, while it waits for the first URL, instead of during the first load.
        networkExecutor.execute { NirvanaEngine.warmUpScriptEnvironment() }
        holder.addCallback(this)
        isFocusable = true
        isFocusableInTouchMode = true

        val gestureListener = object : GestureDetector.SimpleOnGestureListener() {
            override fun onDown(e: MotionEvent): Boolean {
                if (!scroller.isFinished) {
                    scroller.abortAnimation()
                    removeCallbacks(flingRunnable)
                }
                gestureAxisLock = 0
                gestureAccumX = 0f
                gestureAccumY = 0f
                pullPx = 0f
                pageDrag = PAGE_DRAG_NONE
                pageOwnsGesture = false
                // Queue scroll-target hit-testing onto the render thread so touch-down never
                // blocks the Android UI thread if a JS timer currently holds engineLock.
                synchronized(scrollTargetLock) {
                    hasPendingBeginGesture = true
                    pendingBeginGestureX = e.x * RENDER_SCALE
                    pendingBeginGestureY = e.y * RENDER_SCALE
                }
                return true
            }

            override fun onScroll(
                e1: MotionEvent?,
                e2: MotionEvent,
                distanceX: Float,
                distanceY: Float
            ): Boolean {
                if (pinching) return true
                if (fieldMenu.isActive) fieldMenu.dismiss()
                // A list of suggestions would stay behind while its field scrolls away.
                datalistPopup.dismiss()
                // The page sees the drag (touch and pointer events) when it listens for
                // one or its touch-action keeps the view from panning this way.
                if (pageDrag != PAGE_DRAG_IGNORED && (pageDrag != PAGE_DRAG_NONE || e1 != null)) {
                    val owns = synchronized(engineLock) {
                        val eng = _engine ?: return@synchronized false
                        if (pageDrag == PAGE_DRAG_NONE) {
                            val start = eng.dragStart(e1!!.x * RENDER_SCALE, e1.y * RENDER_SCALE, e2.x * RENDER_SCALE, e2.y * RENDER_SCALE)
                            pageDrag = if (start == 0) PAGE_DRAG_IGNORED else PAGE_DRAG_TRACKING
                            if (start != 0) drawFrameLocked(eng)
                            start == 2
                        } else {
                            val r = eng.dragMove(e2.x * RENDER_SCALE, e2.y * RENDER_SCALE)
                            drawFrameLocked(eng)
                            r
                        }
                    }
                    pageOwnsGesture = owns
                    if (owns) {
                        nudgeLoop()
                        return true
                    }
                }
                val s = viewToLogicalScale()
                var dx = distanceX / s
                var dy = distanceY / s
                if (kotlin.math.abs(dx) < 0.25f && kotlin.math.abs(dy) < 0.25f) return true
                gestureAccumX += kotlin.math.abs(dx)
                gestureAccumY += kotlin.math.abs(dy)
                if (gestureAxisLock == 0 && (gestureAccumX + gestureAccumY) >= 4f) {
                    gestureAxisLock = if (gestureAccumY * 1.15f >= gestureAccumX) 1 else 2
                }
                if (gestureAxisLock == 1) {
                    dx = 0f
                } else if (gestureAxisLock == 2) {
                    dy = 0f
                }
                // Dragging down at the very top of the page pulls to refresh instead of scrolling.
                val pull = onPullListener
                if (pull != null && gestureAxisLock == 1 && (pullPx > 0f || (distanceY < 0f && cachedScrollY <= 0.5f))) {
                    pullPx = (pullPx - distanceY * 0.5f).coerceAtLeast(0f)
                    pull(pullPx, false)
                    if (pullPx > 0f) return true
                }
                if (kotlin.math.abs(dx) < 0.05f && kotlin.math.abs(dy) < 0.05f) return true
                lastScrollActivityNs = System.nanoTime()
                synchronized(scrollTargetLock) {
                    hasPendingAbsScroll = false
                    pendingScrollDeltaX += dx
                    pendingScrollDeltaY += dy
                }
                onScrollDeltaListener?.invoke(if (gestureAxisLock == 2) 0f else distanceY)
                // Scroll events and lazy loading run on the event loop: keep it at full rate.
                nudgeLoop()
                scheduleScrollRender()
                return true
            }

            override fun onFling(
                e1: MotionEvent?,
                e2: MotionEvent,
                velocityX: Float,
                velocityY: Float
            ): Boolean {
                // The page took this drag (a slider, a canvas, a carousel): no fling.
                if (pageOwnsGesture || pinching) return true
                // A pull-to-refresh drag doesn't fling the page.
                if (pullPx > 0f) return true
                // Enforce dominant-axis lock on flings so vertical reading flings never drift sideways.
                scroller.abortAnimation()
                flingLastX = 0
                flingLastY = 0
                var vx = -velocityX
                var vy = -velocityY
                val absVx = kotlin.math.abs(vx)
                val absVy = kotlin.math.abs(vy)
                if (gestureAxisLock == 1 || (gestureAxisLock == 0 && (absVy * 1.15f >= absVx || cachedMaxScrollX <= 0.5f && absVy >= absVx * 0.5f))) {
                    vx = 0f
                } else if (gestureAxisLock == 2) {
                    vy = 0f
                }
                scroller.fling(
                    0, 0,
                    vx.toInt(), vy.toInt(),
                    -FLING_RANGE, FLING_RANGE,
                    -FLING_RANGE, FLING_RANGE
                )
                postOnAnimation(flingRunnable)
                return true
            }

            override fun onLongPress(e: MotionEvent) {
                var base: String? = null
                var image: String? = null
                val hit = synchronized(engineLock) {
                    val eng = _engine ?: return
                    base = eng.currentUrl
                    image = eng.imageAddressAt(e.x * RENDER_SCALE, e.y * RENDER_SCALE)
                    eng.hitTest(e.x * RENDER_SCALE, e.y * RENDER_SCALE)
                }
                val href = hit?.href?.takeIf {
                    it.isNotBlank() && hit.tag != "embed" && !it.trim().startsWith("javascript:", ignoreCase = true)
                }
                val listener = onLinkLongPressListener
                // A link, a picture, or a picture inside a link: the sheet offers both.
                if (listener != null && (href != null || image != null)) {
                    performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
                    listener(href?.let { resolveUrl(base, it) }, hit?.text, image)
                    return
                }
                // A text field: focus it, select the word there, and offer Cut, Copy, Paste.
                if (hit?.tag == "input" || hit?.tag == "textarea") {
                    val menu = fieldEdit { it.fieldLongPress(e.x * RENDER_SCALE, e.y * RENDER_SCALE) } ?: return
                    if (selectionUi.isActive) selectionUi.dismiss()
                    performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
                    requestFocus()
                    val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? android.view.inputmethod.InputMethodManager
                    imm?.showSoftInput(this@NirvanaView, 0)
                    fieldMenu.show(menu)
                    return
                }
                val handles = synchronized(engineLock) {
                    val eng = _engine ?: return
                    if (!eng.selectWordAt(e.x * RENDER_SCALE, e.y * RENDER_SCALE)) return
                    drawFrameLocked(eng)
                    eng.selectionHandles()
                }
                performHapticFeedback(android.view.HapticFeedbackConstants.LONG_PRESS)
                selectionScrollX = cachedScrollX
                selectionScrollY = cachedScrollY
                selectionUi.show(handles)
            }

            override fun onDoubleTap(e: MotionEvent): Boolean {
                if (!cachedDoubleTapZooms) return false
                synchronized(engineLock) {
                    val eng = _engine ?: return false
                    if (!eng.doubleTapZoom(e.x * RENDER_SCALE, e.y * RENDER_SCALE)) return false
                    cachedScrollX = eng.scrollX
                    cachedScrollY = eng.scrollY
                    cachedMaxScrollX = eng.maxScrollX
                    cachedMaxScrollY = eng.maxScrollY
                    drawFrameLocked(eng)
                }
                return true
            }

            // On a page where a double tap zooms, a tap is a click only once no second tap
            // follows (as in Chrome); elsewhere it clicks at once.
            override fun onSingleTapConfirmed(e: MotionEvent): Boolean =
                if (cachedDoubleTapZooms) tap(e) else false

            override fun onSingleTapUp(e: MotionEvent): Boolean =
                if (cachedDoubleTapZooms) true else tap(e)

            private fun tap(e: MotionEvent): Boolean {
                // A tap puts the field's caret where it lands; the edit toolbar goes.
                if (fieldMenu.isActive) fieldMenu.dismiss()
                // A tap while text is selected ends the selection, as in other browsers.
                if (selectionUi.isActive) {
                    selectionUi.dismiss()
                    return true
                }
                // Report the tap as a click, so accessibility services see it.
                performClick()
                val wasFocused = synchronized(engineLock) { _engine?.isInputFocused == true }
                val (hit, isInputFocused, baseHref) = synchronized(engineLock) {
                    val eng = _engine ?: return false
                    val target = eng.handleClick(e.x * RENDER_SCALE, e.y * RENDER_SCALE)
                    val focused = eng.isInputFocused
                    if (target != null || wasFocused || focused) {
                        drawFrameLocked(eng)
                    }
                    Triple(target, focused, eng.currentUrl)
                }

                val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? android.view.inputmethod.InputMethodManager
                if (isInputFocused) {
                    requestFocus()
                    // Another field may want another keyboard (numbers, email, password).
                    imm?.restartInput(this@NirvanaView)
                    imm?.showSoftInput(this@NirvanaView, 0) // explicit: the user tapped a field
                    refreshDatalist()
                } else {
                    requestFocus()
                    imm?.hideSoftInputFromWindow(windowToken, 0)
                    datalistPopup.dismiss()
                }

                nudgeLoop()
                synchronized(engineLock) { _engine?.let { deliverPageHandoffs(it) } }
                val fileRequest = synchronized(engineLock) { _engine?.takeFileChooser() }
                if (fileRequest != null) {
                    imm?.hideSoftInputFromWindow(windowToken, 0)
                    val chooser = onFileChooserListener
                    if (chooser != null) chooser(fileRequest) else deliverChosenFiles(null)
                    return true
                }
                val valueRequest = synchronized(engineLock) { _engine?.takeValuePicker() }
                if (valueRequest != null) {
                    imm?.hideSoftInputFromWindow(windowToken, 0)
                    ValuePicker.show(
                        context,
                        valueRequest,
                        onPick = { v ->
                            synchronized(engineLock) {
                                val eng = _engine
                                if (eng != null && eng.choosePickerValue(v)) drawFrameLocked(eng)
                            }
                            nudgeLoop()
                        },
                        onCancel = { synchronized(engineLock) { _engine?.cancelValuePicker() } },
                    )
                    return true
                }
                val picker = synchronized(engineLock) { _engine?.takeSelectPicker() }
                if (picker != null) {
                    imm?.hideSoftInputFromWindow(windowToken, 0)
                    SelectPicker.show(
                        context,
                        picker,
                        onPick = { chosen ->
                            synchronized(engineLock) {
                                val eng = _engine
                                if (eng != null && eng.chooseSelectOptions(chosen)) drawFrameLocked(eng)
                            }
                            nudgeLoop()
                        },
                        onCancel = { synchronized(engineLock) { _engine?.cancelSelectPicker() } },
                    )
                    return true
                }
                if (hit != null && (hit.tag == "video" || hit.tag == "audio") && !hit.href.isNullOrEmpty()) {
                    val media = if (hit.href.startsWith("mse:") || hit.href.startsWith("blob:")) {
                        hit.href
                    } else {
                        resolveUrl(baseHref, hit.href)
                    }
                    val handler = onMediaClickListener
                    if (handler != null) {
                        handler.invoke(media, baseHref, hit.text)
                        return true
                    }
                }
                if (hit != null && hit.tag == "embed" && !hit.href.isNullOrEmpty()) {
                    val handler = onEmbedClickListener
                    if (handler != null) {
                        handler.invoke(hit.href, hit.text)
                    } else {
                        loadUrl(hit.href)
                    }
                    return true
                }
                if (hit != null && !hit.href.isNullOrEmpty()) {
                    val resolved = resolveUrl(baseHref, hit.href)
                    // A call, mail, message, map or app link opens its app.
                    if (AppLinks.isAppLink(resolved)) {
                        onAppLinkListener?.invoke(resolved)
                        return true
                    }
                    // `target="_blank"` opens the link in a new tab, as in other browsers.
                    val newTab = onNewTabListener
                    if (hit.newTab && newTab != null) {
                        newTab.invoke(resolved)
                        return true
                    }
                    val listener = onLinkClickListener
                    if (listener != null) {
                        listener.invoke(resolved)
                    } else {
                        loadUrl(resolved)
                    }
                    return true
                }
                // Custom video players (YouTube/Vimeo/HLS.js/Video.js) call video.play() inside
                // a click listener on an overlay button; launch the native player when that fires.
                val jsMedia = evaluateJs("typeof __nirvanaTakePlayedMedia==='function'?__nirvanaTakePlayedMedia():''")
                if (!jsMedia.isNullOrBlank()) {
                    val handler = onMediaClickListener
                    if (handler != null) {
                        try {
                            val obj = org.json.JSONObject(jsMedia)
                            val rawUrl = obj.optString("url")
                            if (rawUrl.isNotBlank()) {
                                val media = if (rawUrl.startsWith("mse:") || rawUrl.startsWith("blob:")) {
                                    rawUrl
                                } else {
                                    resolveUrl(baseHref, rawUrl)
                                }
                                handler.invoke(media, baseHref, obj.optString("info").ifBlank { null })
                                return true
                            }
                        } catch (_: Exception) {
                        }
                    }
                }
                return false
            }
        }

        gestureDetector = GestureDetector(context, gestureListener)
        scheduleLoop(100L)
    }

    private fun resolveUrl(baseUrl: String?, rawHref: String): String {
        val cleaned = rawHref.trim()
        if (cleaned.startsWith("http://") || cleaned.startsWith("https://") || cleaned.startsWith("data:")) {
            return cleaned
        }
        if (cleaned.startsWith("//")) {
            return "https:$cleaned"
        }
        return try {
            if (!baseUrl.isNullOrBlank()) {
                URL(URL(baseUrl), cleaned).toString()
            } else {
                cleaned
            }
        } catch (_: Exception) {
            cleaned
        }
    }

    override fun onCreateInputConnection(outAttrs: android.view.inputmethod.EditorInfo): android.view.inputmethod.InputConnection? {
        // The keyboard the focused field asks for: its layout (numbers, email, password...)
        // and the label of its Enter key.
        val info = synchronized(engineLock) { _engine?.focusedInputInfo }
        val keyboard = keyboardFor(info)
        outAttrs.inputType = keyboard.inputType
        outAttrs.imeOptions = keyboard.imeOptions
        val multiline = (keyboard.inputType and android.text.InputType.TYPE_TEXT_FLAG_MULTI_LINE) != 0

        return object : android.view.inputmethod.BaseInputConnection(this, true) {
            override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
                // Some keyboards type Enter as a new-line character.
                if (text?.toString() == "\n") {
                    pressEnterKey(android.view.inputmethod.EditorInfo.IME_ACTION_UNSPECIFIED, multiline)
                    return true
                }
                // The committed text replaces the word the keyboard was composing.
                synchronized(engineLock) {
                    val eng = _engine ?: return false
                    eng.commitText(text?.toString().orEmpty())
                    drawFrameLocked(eng)
                }
                refreshDatalist()
                return true
            }

            // A predictive keyboard's word in progress shows in the field as it is typed.
            override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
                synchronized(engineLock) {
                    val eng = _engine ?: return false
                    eng.setComposingText(text?.toString().orEmpty())
                    drawFrameLocked(eng)
                }
                refreshDatalist()
                return true
            }

            override fun finishComposingText(): Boolean {
                synchronized(engineLock) {
                    val eng = _engine ?: return false
                    eng.finishComposingText()
                    drawFrameLocked(eng)
                }
                return true
            }

            // The keyboard reads the words around the caret for its suggestions and for
            // capitalising a new sentence.
            override fun getTextBeforeCursor(n: Int, flags: Int): CharSequence {
                val (text, caret) = synchronized(engineLock) {
                    val eng = _engine ?: return ""
                    Pair(eng.focusedText.orEmpty(), eng.focusedCaret)
                }
                val end = caretOffset(text, caret)
                return text.substring(maxOf(0, end - n.coerceAtLeast(0)), end)
            }

            override fun getTextAfterCursor(n: Int, flags: Int): CharSequence {
                val (text, caret) = synchronized(engineLock) {
                    val eng = _engine ?: return ""
                    Pair(eng.focusedText.orEmpty(), eng.focusedCaret)
                }
                val start = caretOffset(text, caret)
                return text.substring(start, minOf(text.length, start + n.coerceAtLeast(0)))
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                if (beforeLength > 0) {
                    synchronized(engineLock) {
                        val eng = _engine ?: return false
                        repeat(beforeLength) {
                            eng.deleteBackward()
                        }
                        drawFrameLocked(eng)
                    }
                    refreshDatalist()
                }
                return true
            }

            // The keyboard moves the caret or selects (cursor keys, a swipe on the space
            // bar, its own Select all). Its offsets count UTF-16 units; the engine counts
            // characters.
            override fun setSelection(start: Int, end: Int): Boolean {
                synchronized(engineLock) {
                    val eng = _engine ?: return false
                    val text = eng.focusedText.orEmpty()
                    eng.fieldSetSelection(charIndex(text, start), charIndex(text, end))
                    drawFrameLocked(eng)
                }
                return true
            }

            override fun getSelectedText(flags: Int): CharSequence? =
                synchronized(engineLock) { _engine?.fieldSelectedText() }

            override fun performContextMenuAction(id: Int): Boolean {
                val clip = context.getSystemService(Context.CLIPBOARD_SERVICE) as? android.content.ClipboardManager
                when (id) {
                    android.R.id.selectAll -> fieldEdit { it.fieldSelectAll() }
                    android.R.id.copy -> synchronized(engineLock) { _engine?.fieldSelectedText() }
                        ?.let { clip?.setPrimaryClip(android.content.ClipData.newPlainText("text", it)) }
                    android.R.id.cut -> fieldEdit { it.fieldCut() }
                        ?.let { clip?.setPrimaryClip(android.content.ClipData.newPlainText("text", it)) }
                    android.R.id.paste, android.R.id.pasteAsPlainText ->
                        clip?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(context)?.toString()
                            ?.let { text -> fieldEdit { it.fieldPaste(text) } }
                    else -> return false
                }
                return true
            }

            override fun performEditorAction(editorAction: Int): Boolean {
                pressEnterKey(editorAction, multiline)
                return true
            }

            override fun sendKeyEvent(event: android.view.KeyEvent): Boolean {
                if (event.action == android.view.KeyEvent.ACTION_DOWN) {
                    if (event.keyCode == android.view.KeyEvent.KEYCODE_ENTER ||
                        event.keyCode == android.view.KeyEvent.KEYCODE_NUMPAD_ENTER
                    ) {
                        pressEnterKey(android.view.inputmethod.EditorInfo.IME_ACTION_UNSPECIFIED, multiline)
                        return true
                    }
                    if (event.keyCode == android.view.KeyEvent.KEYCODE_DEL) {
                        synchronized(engineLock) {
                            val eng = _engine ?: return false
                            eng.deleteBackward()
                            drawFrameLocked(eng)
                        }
                        refreshDatalist()
                        return true
                    } else if (event.unicodeChar != 0) {
                        val charStr = event.unicodeChar.toChar().toString()
                        synchronized(engineLock) {
                            val eng = _engine ?: return false
                            eng.insertText(charStr)
                            drawFrameLocked(eng)
                        }
                        refreshDatalist()
                        return true
                    }
                }
                return super.sendKeyEvent(event)
            }
        }
    }

    /** The UTF-16 offset in [text] of the caret, which the engine counts in characters. */
    /** A UTF-16 offset in [text] as a character (code point) index, for the engine. */
    private fun charIndex(text: String, utf16: Int): Int = text.codePointCount(0, utf16.coerceIn(0, text.length))

    private fun caretOffset(text: String, caret: Int): Int {
        if (caret <= 0) return 0
        val cps = text.codePointCount(0, text.length)
        return text.offsetByCodePoints(0, minOf(caret, cps))
    }

    private fun keyboardFor(info: String?): KeyboardSpec.Keyboard {
        val json = try {
            if (info == null) null else org.json.JSONObject(info)
        } catch (_: org.json.JSONException) {
            null
        }
        return KeyboardSpec.of(
            type = json?.optString("type").orEmpty(),
            inputMode = json?.optString("inputmode").orEmpty(),
            enterKeyHint = json?.optString("enterkeyhint").orEmpty(),
            multiline = json?.optBoolean("multiline") == true,
            inForm = json?.optBoolean("in_form") == true,
            hasNext = json?.optBoolean("has_next") == true,
            hasPrevious = json?.optBoolean("has_previous") == true,
        )
    }

    /**
     * The keyboard's Enter key or action button: the page gets Enter (a new line in a
     * textarea, a form submission in a field). The keyboard closes when the form was
     * submitted, and on Done, which also leaves the field.
     */
    private fun pressEnterKey(editorAction: Int, multiline: Boolean) {
        datalistPopup.dismiss()
        val next = editorAction == android.view.inputmethod.EditorInfo.IME_ACTION_NEXT
        if (next || editorAction == android.view.inputmethod.EditorInfo.IME_ACTION_PREVIOUS) {
            // Next / Previous: on to the form's adjacent field, keyboard open.
            val moved = synchronized(engineLock) {
                val eng = _engine ?: return
                val moved = eng.focusAdjacentField(next)
                if (moved) drawFrameLocked(eng)
                moved
            }
            if (moved) {
                nudgeLoop()
                val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? android.view.inputmethod.InputMethodManager
                // The next field may want another keyboard (email, numbers, password).
                imm?.restartInput(this)
                refreshDatalist()
                return
            }
        }
        val done = editorAction == android.view.inputmethod.EditorInfo.IME_ACTION_DONE
        val submitted = synchronized(engineLock) {
            val eng = _engine ?: return
            val sent = eng.pressEnter()
            if (done && !multiline) eng.blur()
            drawFrameLocked(eng)
            sent
        }
        nudgeLoop()
        if (submitted || (done && !multiline)) {
            val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? android.view.inputmethod.InputMethodManager
            imm?.hideSoftInputFromWindow(windowToken, 0)
        }
    }

    fun setOnLinkClickListener(listener: OnLinkClickListener?) {
        this.onLinkClickListener = if (listener != null) { { url: String -> listener.onLinkClick(url) } } else null
    }

    /** The page's vertical scroll (CSS pixels) as of the last frame drawn. */
    val pageScrollY: Float get() = cachedScrollY

    private var scrollTopAnimator: android.animation.ValueAnimator? = null

    /** Glides the page back to its top with an ease-out; a touch on the page stops it. */
    fun smoothScrollToTop() {
        scrollTopAnimator?.cancel()
        scroller.abortAnimation()
        val startX = cachedScrollX
        val startY = cachedScrollY
        if (startY <= 0.5f) return
        scrollTopAnimator = android.animation.ValueAnimator.ofFloat(1f, 0f).apply {
            duration = (260 + startY / 50f).toLong().coerceAtMost(560L)
            interpolator = android.view.animation.DecelerateInterpolator(2.2f)
            addUpdateListener { a ->
                val f = a.animatedValue as Float
                synchronized(scrollTargetLock) {
                    pendingAbsScrollX = startX
                    pendingAbsScrollY = startY * f
                    hasPendingAbsScroll = true
                }
                scheduleScrollRender()
            }
            start()
        }
    }

    fun requestRender() {
        post {
            synchronized(engineLock) {
                val eng = _engine ?: return@post
                drawFrameLocked(eng)
            }
        }
    }

    /**
     * Synchronous script evaluation: runs on the caller's thread and returns the result
     * as a string (the player uses it to ask the page about blobs and media state).
     */
    fun evaluateJs(script: String): String? = synchronized(engineLock) {
        val eng = _engine ?: return null
        try {
            eng.evaluateJs(script)
        } catch (_: Exception) {
            null
        }
    }

    fun markContentLoaded() {
        hasLoadedContent = true
    }

    /**
     * Loads HTML content and triggers a re-render at current DPI + user zoom scale.
     */
    /** Takes a text selection's handles and toolbar away (a new page, a closed tab). */
    fun dismissTextSelection() {
        selectionScrollX = Float.NaN
        selectionScrollY = Float.NaN
        if (selectionUi.isActive) selectionUi.dismiss(clearSelection = false)
    }

    fun loadHtml(html: String, css: String = "") {
        dismissTextSelection()
        currentHtml = html
        currentCss = css
        hasLoadedContent = true
        post {
            synchronized(engineLock) {
                val eng = ensureEngineLocked()
                eng.setScale(currentScale())
                eng.loadHtml(html, css)
                eng.render()
                drawFrameLocked(eng)
            }
        }
    }

    fun loadUrl(url: String) {
        dismissTextSelection()
        post { datalistPopup.dismiss() }
        hasLoadedContent = true
        val tabEngine = synchronized(engineLock) {
            val eng = ensureEngineLocked()
            allocateBuffers(eng.width, eng.height)
            eng
        }
        val snapPtr = tabEngine.beginNavPrefetch(url)
        if (snapPtr == 0L) return

        activeNavigationFuture?.cancel(true)
        val navStart = android.os.SystemClock.elapsedRealtime()
        activeNavigationFuture = networkExecutor.submit {
            val resPtr = try {
                tabEngine.executeNavPrefetch(snapPtr, url)
            } catch (e: Exception) {
                android.util.Log.e("NirvanaView", "Navigation exception for ${DiagLog.hostOf(url)}", e)
                0L
            }
            if (resPtr == 0L) return@submit
            val fetchedAt = android.os.SystemClock.elapsedRealtime()

            val committed = tabEngine.commitNavResult(resPtr, true)
            val paintedAt = android.os.SystemClock.elapsedRealtime()
            // Network vs. parse+style+layout+first paint, per navigation.
            DiagLog.i(
                "NirvanaPaint",
                "fetch=${fetchedAt - navStart}ms commit=${paintedAt - fetchedAt}ms first_paint=${paintedAt - navStart}ms host=${DiagLog.hostOf(url)}"
            )
            if (committed) {
                post {
                    // Only blit when the loaded tab is still the visible one.
                    synchronized(engineLock) {
                        val currentEng = _engine
                        if (currentEng != null && currentEng.tabId == tabEngine.tabId) {
                            drawFrameLocked(currentEng)
                        }
                    }
                    // The frame is on screen: the page's script realm is built now, on the
                    // network thread, whose script environment was compiled at start-up.
                    try {
                        networkExecutor.execute { tabEngine.prepareDeferredRealm() }
                    } catch (_: java.util.concurrent.RejectedExecutionException) {
                    }
                }
            }
        }
    }

    // Taps reach the page through the gesture detector; this keeps the click
    // accessibility event that a plain View sends.
    override fun performClick(): Boolean = super.performClick()

    // performClick() runs from the gesture detector's onSingleTapUp, which lint can't follow.
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (event.actionMasked == MotionEvent.ACTION_DOWN) scrollTopAnimator?.cancel()
        // Two fingers zoom the page; the single-finger gestures stand by until they lift.
        scaleDetector.onTouchEvent(event)
        if (pinching) {
            if (event.actionMasked == MotionEvent.ACTION_UP || event.actionMasked == MotionEvent.ACTION_CANCEL) pinching = false
            // The detector still sees the fingers, so it does not take the pinch for a tap or a long press.
            val cancel = MotionEvent.obtain(event).apply { action = MotionEvent.ACTION_CANCEL }
            gestureDetector.onTouchEvent(cancel)
            cancel.recycle()
            return true
        }
        val handled = gestureDetector.onTouchEvent(event)
        val action = event.actionMasked
        if (pullPx > 0f && (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL)) {
            val distance = if (action == MotionEvent.ACTION_UP) pullPx else 0f
            pullPx = 0f
            onPullListener?.invoke(distance, true)
        }
        if (pageDrag == PAGE_DRAG_TRACKING && (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL)) {
            pageDrag = PAGE_DRAG_NONE
            synchronized(engineLock) {
                val eng = _engine
                if (eng != null) {
                    eng.dragEnd(event.x * RENDER_SCALE, event.y * RENDER_SCALE, action == MotionEvent.ACTION_CANCEL)
                    drawFrameLocked(eng)
                }
            }
            nudgeLoop()
        }
        return handled || super.onTouchEvent(event)
    }

    override fun surfaceCreated(holder: SurfaceHolder) {}

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        val w = (width.coerceAtLeast(1) * RENDER_SCALE).toInt().coerceAtLeast(1)
        val h = (height.coerceAtLeast(1) * RENDER_SCALE).toInt().coerceAtLeast(1)

        synchronized(engineLock) {
            val eng = ensureEngineLocked()

            if (eng.width != w || eng.height != h) {
                eng.resize(w, h)
            }

            eng.setScale(currentScale())

            if (!hasLoadedContent && eng.currentUrl.isNullOrEmpty()) {
                eng.loadHtml(currentHtml, currentCss)
                hasLoadedContent = true
            }
            eng.render()

            surfaceReady = true
            vulkanSurfaceAttached = USE_VULKAN_SURFACE && holder.surface.isValid &&
                eng.attachVulkanSurface(holder.surface, width.coerceAtLeast(1), height.coerceAtLeast(1))
            if (vulkanSurfaceAttached) {
                pixelBitmap?.recycle()
                pixelBitmap = null
                directPixelBuffer = null
            } else {
                allocateBuffers(w, h)
            }
            drawFrameLocked(eng)
        }
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        removeCallbacks(flingRunnable)
        scroller.abortAnimation()
        activeNavigationFuture?.cancel(true)
        activeNavigationFuture = null

        synchronized(engineLock) {
            surfaceReady = false
            vulkanSurfaceAttached = false
            _engine?.detachVulkanSurface()
            pixelBitmap?.recycle()
            pixelBitmap = null
            directPixelBuffer = null
        }
    }

    /**
     * Releases the surface handle and closes every native tab owned by this view.
     */
    fun destroyEngine() {
        datalistPopup.dismiss()
        removeCallbacks(flingRunnable)
        scroller.abortAnimation()
        activeNavigationFuture?.cancel(true)
        activeNavigationFuture = null
        networkExecutor.shutdownNow()
        renderExecutor.shutdownNow()
        loopExecutor.shutdownNow()

        synchronized(engineLock) {
            surfaceReady = false
            vulkanSurfaceAttached = false
            _engine?.detachVulkanSurface()
            nativeTabCloseAll()
            _engine?.close()
            _engine = null
            activeTabId = 0L
            pixelBitmap?.recycle()
            pixelBitmap = null
            directPixelBuffer = null
        }
    }

    private fun allocateBuffers(width: Int, height: Int) {
        if (pixelBitmap?.width != width || pixelBitmap?.height != height) {
            pixelBitmap?.recycle()
            pixelBitmap = createBitmap(width, height)
            directPixelBuffer = ByteBuffer.allocateDirect(width * height * 4)
        }
    }

    private fun drawFrameLocked(eng: NirvanaEngine) {
        val w = eng.width
        val h = eng.height
        if (w <= 0 || h <= 0) return

        cachedScrollX = eng.scrollX
        cachedScrollY = eng.scrollY
        cachedMaxScrollX = eng.maxScrollX
        cachedMaxScrollY = eng.maxScrollY
        val sx = cachedScrollX
        val sy = cachedScrollY
        if ((sx != lastPostedScrollX || sy != lastPostedScrollY) && onPageScrolledListener != null) {
            lastPostedScrollX = sx
            lastPostedScrollY = sy
            post { onPageScrolledListener?.invoke(sx, sy) }
        }
        // The selection's handles move with the text when the page scrolls.
        val zoom = eng.zoomState()
        cachedDoubleTapZooms = zoom > 0f
        cachedPinch = kotlin.math.abs(zoom)
        if ((sx != selectionScrollX || sy != selectionScrollY) && !selectionScrollX.isNaN()) {
            selectionScrollX = sx
            selectionScrollY = sy
            val handles = eng.selectionHandles()
            post { selectionUi.follow(handles) }
        }

        if (vulkanSurfaceAttached && holder.surface.isValid) {
            if (eng.presentSurface()) {
                return
            }
            // Fall back cleanly if the swapchain was lost or presentation failed.
            eng.detachVulkanSurface()
            vulkanSurfaceAttached = false
        }

        if (holder.surface.isValid) {
            val tDirect = android.os.SystemClock.elapsedRealtimeNanos()
            if (eng.presentToSurface(holder.surface)) {
                perfPresentNs += android.os.SystemClock.elapsedRealtimeNanos() - tDirect
                return
            }
        }

        allocateBuffers(w, h)
        val bmp = pixelBitmap ?: return
        val buf = directPixelBuffer ?: return

        val tCopy = android.os.SystemClock.elapsedRealtimeNanos()
        buf.rewind()
        if (!eng.copyPixelsToBuffer(buf)) return

        buf.rewind()
        bmp.copyPixelsFromBuffer(buf)
        val tPresent = android.os.SystemClock.elapsedRealtimeNanos()
        perfCopyNs += tPresent - tCopy

        if (!holder.surface.isValid) return

        var canvas: Canvas? = null
        try {
            canvas = holder.lockCanvas()
            if (canvas != null) {
                canvas.drawColor(android.graphics.Color.WHITE)
                val srcRect = Rect(0, 0, w, h)
                val dstRect = Rect(0, 0, width.coerceAtLeast(1), height.coerceAtLeast(1))
                canvas.drawBitmap(bmp, srcRect, dstRect, bitmapPaint)
            }
        } catch (e: Exception) {
            android.util.Log.e("NirvanaView", "Exception drawing to canvas", e)
        } finally {
            if (canvas != null) {
                holder.unlockCanvasAndPost(canvas)
            }
            perfPresentNs += android.os.SystemClock.elapsedRealtimeNanos() - tPresent
        }
    }

    /**
     * Captures a compact scaled snapshot of the current rendered framebuffer for the
     * visual tab switcher grid. Returns null if no frame has been painted yet.
     */
    fun captureThumbnail(maxWidth: Int = 360): Bitmap? = synchronized(engineLock) {
        val bmp = pixelBitmap ?: run {
            val eng = _engine ?: return@synchronized null
            val w = eng.width
            val h = eng.height
            if (w <= 0 || h <= 0) return@synchronized null
            val tmp = createBitmap(w, h)
            val buf = ByteBuffer.allocateDirect(w * h * 4)
            if (!eng.copyPixelsToBuffer(buf)) {
                tmp.recycle()
                return@synchronized null
            }
            buf.rewind()
            tmp.copyPixelsFromBuffer(buf)
            tmp
        }
        if (bmp.isRecycled || bmp.width <= 0 || bmp.height <= 0) return null
        val targetW = maxWidth.coerceIn(64, bmp.width)
        val aspect = bmp.height.toFloat() / bmp.width.toFloat()
        val targetH = (targetW * aspect).toInt().coerceIn(64, 520)
        return try {
            val scaled = bmp.scale(targetW, targetH)
            if (bmp !== pixelBitmap) bmp.recycle()
            scaled
        } catch (_: OutOfMemoryError) {
            if (bmp !== pixelBitmap) bmp.recycle()
            null
        }
    }
}
