package com.nirvana.browser.engine

import java.io.Closeable
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Interactive target hit by a touch or pointer event.
 */
data class HitTarget(
    val tag: String,
    val href: String?,
    val text: String?,
    /** The link opens in a new tab (`target="_blank"` or a named target). */
    val newTab: Boolean = false,
)

/**
 * High-resolution performance metrics for individual rendering lifecycle stages.
 */
data class FrameMetrics(
    val parseMs: Float,
    val styleMs: Float,
    val layoutMs: Float,
    val rasterMs: Float,
    val totalMs: Float
)

/**
 * Idiomatic Kotlin wrapper around the high-performance Rust Nirvana Browser Engine.
 * Manages native lifecycle, HTML/CSS loading, layout execution, and pixel extraction.
 *
 * A handle addresses exactly one native tab (engine handle = tab id). Use
 * [attachToTab] for tabs owned by the session and the constructor for a standalone
 * engine that is destroyed on [close].
 */
class NirvanaEngine internal constructor(
    initialHandle: Long,
    private val ownsTab: Boolean
) : Closeable, AutoCloseable {

    private var nativePtr: Long = initialHandle
    private var stableTabId: Long = initialHandle
    private val closed = AtomicBoolean(false)

    /** Creates a standalone engine with its own tab; [close] destroys the tab. */
    constructor(initialWidth: Int = 1080, initialHeight: Int = 1920) : this(0L, true) {
        val handle = nativeCreate(
            initialWidth.coerceAtLeast(1),
            initialHeight.coerceAtLeast(1)
        )
        nativePtr = handle
        stableTabId = handle
        checkHandle()
    }

    private fun checkHandle() {
        check(nativePtr != 0L) { "Failed to initialize native NirvanaEngine instance" }
    }

    /**
     * Stable native tab id addressed by this handle. It survives [close] so a
     * navigation result can still be committed for a swapped-away or closed tab.
     */
    val tabId: Long
        get() = stableTabId

    /** True once [close] ran; a closed handle must not be used again. */
    val isClosed: Boolean
        get() = closed.get()

    /** Viewport width in pixels. */
    val width: Int
        @Synchronized get() {
            checkOpen()
            return nativeGetWidth(nativePtr)
        }

    /** Viewport height in pixels. */
    val height: Int
        @Synchronized get() {
            checkOpen()
            return nativeGetHeight(nativePtr)
        }

    /**
     * Updates the scale factor (e.g. mobile DPR / display density).
     */
    @Synchronized
    fun setScale(scale: Float) {
        checkOpen()
        nativeSetScale(nativePtr, scale)
    }

    /** Viewport scale factor (density ratio). */
    val scale: Float
        @Synchronized get() {
            checkOpen()
            return nativeGetScale(nativePtr)
        }

    /**
     * Loads and parses an HTML document with optional CSS rules.
     */
    @Synchronized
    fun loadHtml(html: String, css: String = "") {
        checkOpen()
        nativeLoadHtml(nativePtr, html, css)
    }

    /**
     * Navigates to a given URL string over the network or protocol handler.
     * Fetches document, resolves external linked stylesheets, and executes layout rendering.
     * Returns true on success, false on failure.
     */
    @Synchronized
    fun navigate(url: String): Boolean {
        checkOpen()
        return nativeNavigate(nativePtr, url)
    }

    /**
     * Captures a lock-free snapshot pointer for off-thread downloading. Must be consumed by [executeNavPrefetch].
     */
    @Synchronized
    fun beginNavPrefetch(url: String): Long {
        if (closed.get() || nativePtr == 0L) return 0L
        applySystemProxy()
        return nativeBeginNavPrefetch(nativePtr, url)
    }

    /**
     * Performs HTTP fetching and concurrent subresource prefetching without locking the UI render engine.
     */
    fun executeNavPrefetch(snapshotPtr: Long, url: String): Long {
        if (snapshotPtr == 0L) return 0L
        return nativeExecuteNavPrefetch(snapshotPtr, url)
    }

    /**
     * Commits (or frees when [apply] is false) a prefetched navigation result into the engine.
     * Uses the stable tab id so a result can still be committed after the tab was
     * switched away from (the wrapper handle stays valid while the tab lives).
     */
    @Synchronized
    fun commitNavResult(resultPtr: Long, apply: Boolean): Boolean {
        if (resultPtr == 0L) return false
        val targetPtr = tabId
        return nativeCommitNavResult(targetPtr, resultPtr, apply && targetPtr != 0L)
    }

    /** The canonical URL of the currently loaded document, or null if none. */
    val currentUrl: String?
        @Synchronized get() {
            checkOpen()
            return nativeGetCurrentUrl(nativePtr)
        }

    /** The last navigation error string, or null if last navigation succeeded. */
    val lastError: String?
        @Synchronized get() {
            checkOpen()
            return nativeGetLastError(nativePtr)
        }

    /**
     * Resizes the engine's viewport dimensions.
     */
    @Synchronized
    fun resize(newWidth: Int, newHeight: Int) {
        checkOpen()
        nativeResize(nativePtr, newWidth.coerceAtLeast(1), newHeight.coerceAtLeast(1))
    }

    /**
     * Executes the layout and rasterization pipeline.
     */
    @Synchronized
    fun render() {
        checkOpen()
        nativeRender(nativePtr)
    }

    /**
     * Retrieves the rasterized 32-bit RGBA pixel buffer.
     * Dimensions are [width] x [height] x 4 bytes.
     */
    @Synchronized
    fun getPixels(): ByteArray {
        checkOpen()
        return nativeGetPixels(nativePtr)
    }

    /**
     * Copies the rasterized pixels directly into a pre-allocated direct [java.nio.ByteBuffer].
     * Zero-allocation transfer mechanism eliminating GC churn.
     * Returns true on success, false if the buffer capacity is insufficient or native copy fails.
     */
    @Synchronized
    /** Where the last navigation's fetch time went, for the diagnostics log. */
    fun lastLoadBreakdown(): String {
        checkOpen()
        return nativeLastLoadBreakdown(nativePtr) ?: ""
    }

    /** Copies the current frame straight into [surface]; false when it cannot be locked. */
    fun presentToSurface(surface: android.view.Surface): Boolean {
        checkOpen()
        return nativePresentToSurface(nativePtr, surface)
    }

    fun copyPixelsToBuffer(directBuffer: java.nio.ByteBuffer): Boolean {
        checkOpen()
        require(directBuffer.isDirect) { "Buffer must be allocated via ByteBuffer.allocateDirect()" }
        return nativeCopyPixelsToBuffer(nativePtr, directBuffer) == 0
    }

    /**
     * Attaches an Android [android.view.Surface] for zero-readback Vulkan swapchain presentation.
     * Returns `true` when active, `false` when CPU/Canvas fallback should be used.
     */
    @Synchronized
    fun attachVulkanSurface(surface: android.view.Surface, width: Int, height: Int): Boolean {
        checkOpen()
        return nativeAttachVulkanSurface(nativePtr, surface, width.coerceAtLeast(1), height.coerceAtLeast(1))
    }

    /** Detaches any active Vulkan swapchain/surface before the Android surface is destroyed. */
    @Synchronized
    fun detachVulkanSurface() {
        if (!closed.get() && nativePtr != 0L) {
            nativeDetachVulkanSurface(nativePtr)
        }
    }

    /** Renders and presents directly onto the attached Vulkan swapchain without CPU readback. */
    @Synchronized
    fun presentSurface(): Boolean {
        checkOpen()
        return nativePresentSurface(nativePtr)
    }

    /** Horizontal scroll offset in pixels. */
    val scrollX: Float
        @Synchronized get() {
            checkOpen()
            return nativeGetScrollX(nativePtr)
        }

    /** Vertical scroll offset in pixels. */
    val scrollY: Float
        @Synchronized get() {
            checkOpen()
            return nativeGetScrollY(nativePtr)
        }

    /** Maximum horizontal scroll offset in pixels. */
    val maxScrollX: Float
        @Synchronized get() {
            checkOpen()
            return nativeGetMaxScrollX(nativePtr)
        }

    /** Maximum vertical scroll offset in pixels. */
    val maxScrollY: Float
        @Synchronized get() {
            checkOpen()
            return nativeGetMaxScrollY(nativePtr)
        }

    /**
     * Starts a touch gesture at screen point (x, y), in the same pixels as [handleClick].
     * The [scrollBy] calls that follow move the scroll box under that point (a carousel,
     * a chat pane, a list inside a popup) when it can scroll that way, else the page.
     */
    @Synchronized
    fun beginScrollGesture(screenX: Float, screenY: Float) {
        checkOpen()
        nativeBeginScrollGesture(nativePtr, screenX, screenY)
    }

    /**
     * Scrolls the viewport by the given delta (dx, dy).
     */
    @Synchronized
    fun scrollBy(dx: Float, dy: Float) {
        checkOpen()
        nativeScrollBy(nativePtr, dx, dy)
    }

    /**
     * Sets the viewport scroll offset to the specified (x, y) coordinates.
     */
    @Synchronized
    fun scrollTo(x: Float, y: Float) {
        checkOpen()
        nativeScrollTo(nativePtr, x, y)
    }

    /**
     * Performs a hit-test at the given screen coordinates (x, y).
     * Returns a [HitTarget] if an element or link was tapped, or null otherwise.
     */
    @Synchronized
    fun hitTest(screenX: Float, screenY: Float): HitTarget? {
        checkOpen()
        val json = nativeHitTest(nativePtr, screenX, screenY) ?: return null
        if (json.isEmpty()) return null
        return parseHitTargetJson(json)
    }

    /**
     * Handles a click or tap at (screenX, screenY).
     * If an interactive form control (<input> or <textarea>) is clicked,
     * focuses it, positions the caret, and returns the HitTarget.
     * If a non-input is clicked, blurs.
     */
    @Synchronized
    fun handleClick(screenX: Float, screenY: Float): HitTarget? {
        checkOpen()
        val json = nativeHandleClick(nativePtr, screenX, screenY) ?: return null
        if (json.isEmpty()) return null
        return parseHitTargetJson(json)
    }

    /** Returns true if an <input> or <textarea> element currently has focus. */
    val isInputFocused: Boolean
        @Synchronized get() {
            checkOpen()
            return nativeIsInputFocused(nativePtr)
        }

    /** Inserts text at the current caret position of the focused form control. */
    @Synchronized
    fun insertText(text: String) {
        checkOpen()
        nativeInsertText(nativePtr, text)
    }

    /** The keyboard's word in progress (a predictive keyboard's underlined word). */
    @Synchronized
    fun setComposingText(text: String) {
        checkOpen()
        nativeSetComposingText(nativePtr, text)
    }

    /** Text the keyboard commits: replaces and ends the word in progress, or is typed. */
    @Synchronized
    fun commitText(text: String) {
        checkOpen()
        nativeCommitText(nativePtr, text)
    }

    /** Ends the keyboard's word in progress where it stands. */
    @Synchronized
    fun finishComposingText() {
        checkOpen()
        nativeFinishComposingText(nativePtr)
    }

    /**
     * The focused field's `<datalist>` suggestions for what is typed so far, as JSON
     * (`[{"value","label"?}]`, best first), or null when it has none to offer.
     */
    val datalistSuggestions: String?
        @Synchronized get() {
            checkOpen()
            return nativeDatalistSuggestions(nativePtr)
        }

    /** Fills the focused field with the suggestion the user picked (the page gets `input`). */
    @Synchronized
    fun chooseDatalistSuggestion(value: String): Boolean {
        checkOpen()
        return nativeChooseDatalistSuggestion(nativePtr, value)
    }

    /** The caret's position in the focused field in characters, or -1 when none has focus. */
    val focusedCaret: Int
        @Synchronized get() {
            checkOpen()
            return nativeFocusedCaret(nativePtr)
        }

    /** Deletes the character before the caret in the focused form control. */
    @Synchronized
    fun deleteBackward() {
        checkOpen()
        nativeDeleteBackward(nativePtr)
    }

    /** Text of the currently focused element, or null if none. */
    val focusedText: String?
        @Synchronized get() {
            checkOpen()
            return nativeGetFocusedText(nativePtr)
        }

    /** Screen bounds [x, y, width, height] of the currently focused element, or null if none. */
    val focusedBounds: FloatArray?
        @Synchronized get() {
            checkOpen()
            return nativeGetFocusedBounds(nativePtr)
        }

    /**
     * What the focused text field asks of the on-screen keyboard, as JSON
     * (`{"tag","type","inputmode","enterkeyhint","autocomplete","multiline","in_form"}`),
     * or null when no text field has focus (see [KeyboardSpec]).
     */
    val focusedInputInfo: String?
        @Synchronized get() {
            checkOpen()
            return nativeFocusedInputInfo(nativePtr)
        }

    /**
     * The keyboard's Enter, Go or Search key in the focused field: a new line in a
     * textarea, otherwise the page's key events and its form's submission. True when a
     * form was submitted.
     */
    @Synchronized
    fun pressEnter(): Boolean {
        checkOpen()
        return nativePressEnter(nativePtr)
    }

    /**
     * The keyboard's Next ([forward]) or Previous key: focuses the form's adjacent text
     * field and scrolls it above the keyboard. False when there is none.
     */
    @Synchronized
    fun focusAdjacentField(forward: Boolean): Boolean {
        checkOpen()
        return nativeFocusAdjacentField(nativePtr, forward)
    }

    /** Removes focus from any focused element. */
    @Synchronized
    fun blur() {
        checkOpen()
        nativeBlur(nativePtr)
    }

    /**
     * Evaluates a JavaScript script string in the active JS runtime context.
     * Returns the evaluation result string, or null on error / empty.
     */
    @Synchronized
    fun evaluateJs(script: String): String? {
        checkOpen()
        return nativeEvaluateJs(nativePtr, script)
    }

    /** Whether pages see `prefers-color-scheme: dark` (the phone's theme). */
    @Synchronized
    fun setPrefersDark(dark: Boolean) {
        checkOpen()
        nativeSetPrefersDark(nativePtr, dark)
    }

    /**
     * The page's `<video>` elements on screen, for inline playback:
     * `{"layers":[{"node","x","y","w","h","src","poster","autoplay","muted","loop",
     * "controls","want","t","vis"}]}`, boxes in surface pixels.
     */
    @Synchronized
    fun videoLayers(): String? {
        checkOpen()
        return nativeVideoLayers(nativePtr)
    }

    /**
     * The file the last navigation turned out to be, once, as JSON
     * (`{"url","filename","mime","size"}`): the page stayed, and the app downloads it.
     */
    @Synchronized
    fun takeDownloadOffer(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeDownloadOffer(nativePtr)
    }

    /** The `Cookie` header this browser sends to [url], for media the player fetches. */
    @Synchronized
    fun cookieHeader(url: String): String? {
        checkOpen()
        return nativeCookieHeader(nativePtr, url)
    }

    /**
     * Steps the active JS event loop timers by [deltaMs] milliseconds and fires expired timers.
     * Returns the number of fired timers.
     */
    @Synchronized
    /** A navigation the page's own scripts started (a redirect page, `location.replace`). */
    fun takeScriptNavigation(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeScriptNavigation(nativePtr)
    }

    /** URLs the page opened with `window.open` during a tap, to open in new tabs. */
    /**
     * A finger that went down at (downX, downY) started dragging, now at (x, y), in
     * physical pixels. 0: the page ignores drags; 1: it follows them but the view scrolls;
     * 2: the page takes the gesture and the view must not scroll.
     */
    @Synchronized
    fun dragStart(downX: Float, downY: Float, x: Float, y: Float): Int {
        if (nativePtr == 0L) return 0
        return nativeDragStart(nativePtr, downX, downY, x, y)
    }

    /** The dragging finger moved; true when the page owns the gesture. */
    @Synchronized
    fun dragMove(x: Float, y: Float): Boolean {
        if (nativePtr == 0L) return false
        return nativeDragMove(nativePtr, x, y)
    }

    /** The dragging finger lifted, or the gesture was cancelled. */
    @Synchronized
    fun dragEnd(x: Float, y: Float, cancelled: Boolean) {
        if (nativePtr == 0L) return
        nativeDragEnd(nativePtr, x, y, cancelled)
    }

    /**
     * The file chooser a file input asks for after a tap, as JSON
     * (`{"accept":[...],"multiple":bool,"capture":""}`), or null. Answer it with
     * [addChosenFile] for each file, then [finishFileChoice].
     */
    @Synchronized
    fun takeFileChooser(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeFileChooser(nativePtr)
    }

    @Synchronized
    fun addChosenFile(name: String, mime: String, lastModifiedMs: Double, bytes: ByteArray) {
        if (nativePtr == 0L) return
        nativeAddChosenFile(nativePtr, name, mime, lastModifiedMs, bytes)
    }

    @Synchronized
    fun finishFileChoice(cancelled: Boolean) {
        if (nativePtr == 0L) return
        nativeFinishFileChoice(nativePtr, cancelled)
    }

    /** Wake lock change: 1 keep the screen on, 0 let it sleep, -1 no change. */
    @Synchronized
    fun takeWakeLockChange(): Int {
        if (nativePtr == 0L) return -1
        return nativeTakeWakeLockChange(nativePtr)
    }

    /** Whether the page called `window.close()` since the last call. */
    @Synchronized
    fun takeCloseRequest(): Boolean {
        if (nativePtr == 0L) return false
        return nativeTakeCloseRequest(nativePtr)
    }

    /** The URL the page moved to in place (history.pushState, a #fragment) since the last call. */
    @Synchronized
    fun takeUrlChange(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeUrlChange(nativePtr)
    }

    /**
     * Steps [delta] entries through the page's own session history (single-page apps);
     * false when it has none, so the app moves a whole page instead.
     */
    @Synchronized
    fun historyStep(delta: Int): Boolean {
        if (nativePtr == 0L) return false
        return nativeHistoryStep(nativePtr, delta)
    }

    /** Whether the page called `window.print()` since the last call. */
    @Synchronized
    fun takePrintRequest(): Boolean {
        if (nativePtr == 0L) return false
        return nativeTakePrintRequest(nativePtr)
    }

    /** 1 when the page entered fullscreen since the last call, 0 when it left, -1 neither. */
    @Synchronized
    fun takeFullscreenChange(): Int {
        if (nativePtr == 0L) return -1
        return nativeTakeFullscreenChange(nativePtr)
    }

    /** The orientation a fullscreen page locked to ("" to unlock), or null. */
    @Synchronized
    fun takeOrientationRequest(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeOrientationRequest(nativePtr)
    }

    /** Leaves fullscreen (Back); true when the page was fullscreen. */
    @Synchronized
    fun exitFullscreen(): Boolean {
        if (nativePtr == 0L) return false
        return nativeExitFullscreen(nativePtr)
    }

    /** Text the page copied since the last call (clipboard API, copy/cut), or null. */
    @Synchronized
    fun takeClipboardWrite(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeClipboardWrite(nativePtr)
    }

    /** The page's `navigator.share()` request (`{"title","text","url"}`), or null. */
    @Synchronized
    fun takeShareRequest(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeShareRequest(nativePtr)
    }

    /** The picker a tapped date, time or colour field asks for, as JSON, or null (see [ValuePicker]). */
    @Synchronized
    fun takeValuePicker(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeValuePicker(nativePtr)
    }

    /** The pick for the open [ValuePicker] ("" clears the field); true when the value changed. */
    @Synchronized
    fun choosePickerValue(value: String): Boolean {
        if (nativePtr == 0L) return false
        return nativeChoosePickerValue(nativePtr, value)
    }

    @Synchronized
    fun cancelValuePicker() {
        if (nativePtr == 0L) return
        nativeCancelValuePicker(nativePtr)
    }

    /** The picker for a `<select>` the user just tapped, as JSON, or null (see [SelectPicker]). */
    @Synchronized
    fun takeSelectPicker(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeSelectPicker(nativePtr)
    }

    /** Applies the user's pick (option indices); fires the page's input and change events. */
    @Synchronized
    fun chooseSelectOptions(indices: List<Int>): Boolean {
        if (nativePtr == 0L) return false
        return nativeChooseSelectOptions(nativePtr, indices.joinToString(","))
    }

    /** Closes the select picker without a pick. */
    @Synchronized
    fun cancelSelectPicker() {
        if (nativePtr == 0L) return
        nativeCancelSelectPicker(nativePtr)
    }

    /**
     * A file the page asked to save (`<a download>`, a web app's Export button), once, as
     * JSON (`{"url","filename","mime","size","inline"}`). With `inline` true its bytes
     * come from [takeScriptDownloadBytes]; otherwise the address is downloaded.
     */
    @Synchronized
    fun takeScriptDownload(): String? {
        if (nativePtr == 0L) return null
        return nativeTakeScriptDownload(nativePtr)
    }

    /** The bytes of the file [takeScriptDownload] returned last, for a `blob:`/`data:` file. */
    @Synchronized
    fun takeScriptDownloadBytes(): ByteArray? {
        if (nativePtr == 0L) return null
        return nativeTakeScriptDownloadBytes(nativePtr)
    }

    fun takeNewTabRequests(): List<String> {
        if (nativePtr == 0L) return emptyList()
        val raw = nativeTakeNewTabRequests(nativePtr) ?: return emptyList()
        return raw.split('\n').filter { it.isNotBlank() }
    }

    fun stepTimers(deltaMs: Long): Int {
        checkOpen()
        return nativeStepTimers(nativePtr, deltaMs)
    }

    /**
     * Builds the script realm of the page [commitNavResult] just painted, which the commit
     * leaves for after its first frame. Call it on the thread that commits pages, once that
     * frame is on screen; the page's scripts build it themselves if this never runs.
     */
    fun prepareDeferredRealm(): Boolean {
        if (closed.get() || nativePtr == 0L) return false
        return nativePrepareDeferredRealm(nativePtr)
    }

    /** True while the page holds an image animation (GIF/APNG/animated WebP) still playing. */
    @Synchronized
    fun hasActiveAnimations(): Boolean {
        if (closed.get() || nativePtr == 0L) return false
        return nativeHasActiveAnimations(nativePtr)
    }

    /**
     * Walks the page's image animations and swaps any frame that is due.
     * Returns true when at least one frame changed, so the caller can blit.
     */
    @Synchronized
    fun advanceAnimations(): Boolean {
        if (closed.get() || nativePtr == 0L) return false
        return nativeAdvanceAnimations(nativePtr)
    }

    /**
     * Clears all cookies stored in the sovereign CookieJar.
     */
    @Synchronized
    fun clearCookies() {
        checkOpen()
        nativeClearCookies(nativePtr)
    }

    /**
     * Clears all local and session Web Storage across all origins.
     */
    @Synchronized
    fun clearStorage() {
        checkOpen()
        nativeClearStorage(nativePtr)
    }

    /**
     * Clears the in-memory decoded image bitmap cache.
     */
    @Synchronized
    fun clearImageCache() {
        checkOpen()
        nativeClearImageCache(nativePtr)
    }

    /**
     * Retrieves high-resolution timing metrics for the most recent render frame.
     */
    @Synchronized
    fun getFrameMetrics(): FrameMetrics {
        checkOpen()
        val metrics = nativeGetFrameMetrics(nativePtr)
        return if (metrics != null && metrics.size >= 5) {
            FrameMetrics(
                parseMs = metrics[0],
                styleMs = metrics[1],
                layoutMs = metrics[2],
                rasterMs = metrics[3],
                totalMs = metrics[4]
            )
        } else {
            FrameMetrics(0f, 0f, 0f, 0f, 0f)
        }
    }

    /**
     * Retrieves the total count of blocked ad and tracker network requests.
     */
    @Synchronized
    fun getBlockedRequestsCount(): Long {
        checkOpen()
        return nativeGetBlockedCount(nativePtr)
    }

    /**
     * Enables or disables sovereign ad blocking.
     */
    @Synchronized
    fun setAdBlockEnabled(enabled: Boolean) {
        checkOpen()
        nativeSetAdBlockEnabled(nativePtr, enabled)
    }

    /**
     * Returns true if sovereign ad blocking is currently active.
     */
    @Synchronized
    fun isAdBlockEnabled(): Boolean {
        checkOpen()
        return nativeIsAdBlockEnabled(nativePtr)
    }

    /**
     * Parses and registers a custom AdBlock Plus / uBlock filter rule string.
     */
    @Synchronized
    fun addAdBlockRule(rule: String) {
        checkOpen()
        nativeAddAdBlockRule(nativePtr, rule)
    }

    /**
     * Resets the blocked requests counter to zero.
     */
    @Synchronized
    fun resetBlockedCount() {
        checkOpen()
        nativeResetBlockedCount(nativePtr)
    }

    /** The current page printed to PDF (A4, fitted to the paper width), or null if it has not rendered. */
    @Synchronized
    fun exportPdf(): ByteArray? {
        checkOpen()
        return nativeExportPdf(nativePtr)
    }

    /** Title extracted from the current document's `<title>` tag, or null if absent. */
    val pageTitle: String?
        @Synchronized get() {
            checkOpen()
            return nativeGetPageTitle(nativePtr)
        }

    /**
     * Find in page: highlights every match of [query] (ignoring case), the [matchIndex]th
     * brighter, scrolls it into view and returns how many there are.
     */
    @Synchronized
    fun findInPage(query: String, matchIndex: Int): Int {
        checkOpen()
        return nativeFindInPage(nativePtr, query, matchIndex)
    }

    /** Long press on text: selects the word at the point. False when it is not on text. */
    @Synchronized
    fun selectWordAt(x: Float, y: Float): Boolean {
        if (nativePtr == 0L) return false
        return nativeSelectWordAt(nativePtr, x, y)
    }

    /** Moves the selection's start ([start]) or end handle to the point. */
    @Synchronized
    fun dragSelectionHandle(start: Boolean, x: Float, y: Float): Boolean {
        if (nativePtr == 0L) return false
        return nativeDragSelectionHandle(nativePtr, start, x, y)
    }

    /** Selects the page's whole text. */
    @Synchronized
    fun selectAllText() {
        if (nativePtr != 0L) nativeSelectAllText(nativePtr)
    }

    /** Ends the text selection. */
    @Synchronized
    fun clearTextSelection() {
        if (nativePtr != 0L) nativeClearTextSelection(nativePtr)
    }

    /**
     * A long press on a text field: focuses it and selects the word there. Returns the
     * edit menu (`{"box":[l,t,r,b],"selected":bool,"copy":bool}`), or null when the point
     * is not on a field that takes typing.
     */
    @Synchronized
    fun fieldLongPress(x: Float, y: Float): String? {
        if (nativePtr == 0L) return null
        return nativeFieldLongPress(nativePtr, x, y)
    }

    /** The focused field's edit menu JSON, or null. */
    @Synchronized
    fun fieldMenu(): String? = if (nativePtr == 0L) null else nativeFieldMenu(nativePtr)

    /** Select all in the focused field; the edit menu JSON. */
    @Synchronized
    fun fieldSelectAll(): String? = if (nativePtr == 0L) null else nativeFieldSelectAll(nativePtr)

    /** The focused field's selected text (never a password's), or null. */
    @Synchronized
    fun fieldSelectedText(): String? = if (nativePtr == 0L) null else nativeFieldSelectedText(nativePtr)

    /** Cut in the focused field: the text that left it, or null. */
    @Synchronized
    fun fieldCut(): String? = if (nativePtr == 0L) null else nativeFieldCut(nativePtr)

    /** Pastes [text] into the focused field, over its selection. */
    @Synchronized
    fun fieldPaste(text: String) {
        if (nativePtr != 0L) nativeFieldPaste(nativePtr, text)
    }

    /** The keyboard sets the focused field's selection, in characters (`start == end` is the caret). */
    @Synchronized
    fun fieldSetSelection(start: Int, end: Int) {
        if (nativePtr != 0L) nativeFieldSetSelection(nativePtr, start, end)
    }

    /** The focused field's selection as (start, end) in characters, or null. */
    @Synchronized
    fun fieldSelectionRange(): Pair<Int, Int>? {
        if (nativePtr == 0L) return null
        val v = nativeFieldSelectionRange(nativePtr)
        if (v < 0) return null
        return Pair((v ushr 32).toInt(), (v and 0xffffffffL).toInt())
    }

    /** The selected text as a reader sees it, or null. */
    @Synchronized
    fun selectedText(): String? {
        if (nativePtr == 0L) return null
        return nativeSelectedText(nativePtr)
    }

    /**
     * Where the selection's handles go, as JSON in view pixels
     * (`{"start":[x,y,h],"end":[x,y,h],"box":[l,t,r,b]}`), or null with no selection.
     */
    @Synchronized
    fun selectionHandles(): String? {
        if (nativePtr == 0L) return null
        return nativeSelectionHandles(nativePtr)
    }

    /** The picture under the point (a long press), as a whole address, or null. */
    @Synchronized
    fun imageAddressAt(x: Float, y: Float): String? {
        if (nativePtr == 0L) return null
        return nativeImageAddressAt(nativePtr, x, y)
    }

    /** "Save image": offers the picture like a download link ([takeScriptDownload]). */
    @Synchronized
    fun saveImage(address: String): Boolean {
        if (nativePtr == 0L) return false
        return nativeSaveImage(nativePtr, address)
    }

    /** A two-finger pinch starts; false when the page does not let the user zoom. */
    @Synchronized
    fun beginPinch(x: Float, y: Float, span: Float): Boolean {
        if (nativePtr == 0L) return false
        return nativeBeginPinch(nativePtr, x, y, span)
    }

    /** The pinch moves: the page scales with the fingers. Returns the pinch zoom. */
    @Synchronized
    fun updatePinch(x: Float, y: Float, span: Float): Float {
        if (nativePtr == 0L) return 1f
        return nativeUpdatePinch(nativePtr, x, y, span)
    }

    /** The pinch ends. */
    @Synchronized
    fun endPinch() {
        if (nativePtr != 0L) nativeEndPinch(nativePtr)
    }

    /** Double tap: fits the block under the finger to the screen, or zooms back out. */
    @Synchronized
    fun doubleTapZoom(x: Float, y: Float): Boolean {
        if (nativePtr == 0L) return false
        return nativeDoubleTapZoom(nativePtr, x, y)
    }

    /** The pinch zoom now, negated when a double tap does not zoom on this page. */
    @Synchronized
    fun zoomState(): Float {
        if (nativePtr == 0L) return -1f
        return nativeZoomState(nativePtr)
    }

    /** Back or forward: the next page that loads opens scrolled to ([x], [y]), in the units of [scrollX]. */
    @Synchronized
    fun restoreScrollOnNextLoad(x: Float, y: Float) {
        if (nativePtr != 0L) nativeRestoreScrollOnNextLoad(nativePtr, x, y)
    }

    /** Ends Find in page: the highlights go. */
    @Synchronized
    fun clearFind() {
        if (nativePtr == 0L) return
        nativeFindInPage(nativePtr, "", 0)
    }

    /**
     * Extracts clean Reader View HTML from the active document DOM, or null if unsuitable.
     */
    @Synchronized
    fun extractReaderHtml(): String? {
        checkOpen()
        return nativeExtractReaderHtml(nativePtr)
    }

    /**
     * Returns extracted plain text snippet from the current DOM.
     */
    @Synchronized
    fun getPageTextSnippet(maxLen: Int = 2048): String {
        checkOpen()
        return nativeGetPageTextSnippet(nativePtr, maxLen) ?: ""
    }

    /**
     * Applies runtime engine feature & privacy preferences.
     */
    @Synchronized
    fun configure(
        desktopMode: Boolean,
        httpsOnly: Boolean,
        jsEnabled: Boolean,
        forceDark: Boolean,
        doNotTrack: Boolean
    ) {
        checkOpen()
        nativeConfigure(nativePtr, desktopMode, httpsOnly, jsEnabled, forceDark, doNotTrack)
    }

    private fun parseHitTargetJson(json: String): HitTarget? {
        // A real JSON parse: a link or a caption with a quote or a backslash in it reads
        // back as written.
        val o = try {
            org.json.JSONObject(json)
        } catch (_: org.json.JSONException) {
            return null
        }
        val tag = o.optString("tag").takeIf { it.isNotEmpty() } ?: return null
        val href = if (o.isNull("href")) null else o.optString("href").takeIf { it.isNotEmpty() }
        val text = if (o.isNull("text")) null else o.optString("text").takeIf { it.isNotEmpty() }
        return HitTarget(tag, href, text, o.optBoolean("new_tab"))
    }

    @Synchronized
    override fun close() {
        if (closed.compareAndSet(false, true)) {
            val ptr = nativePtr
            nativePtr = 0
            if (ptr != 0L && ownsTab) {
                nativeDestroy(ptr)
            }
        }
    }

    private fun checkOpen() {
        check(!closed.get() && nativePtr != 0L) { "NirvanaEngine has already been closed" }
    }

    // --- Native JNI External Declarations ---

    private external fun nativeCreate(width: Int, height: Int): Long
    private external fun nativeDestroy(enginePtr: Long)
    private external fun nativeLoadHtml(enginePtr: Long, html: String, css: String)
    private external fun nativeResize(enginePtr: Long, width: Int, height: Int)
    private external fun nativeSetScale(enginePtr: Long, scale: Float)
    private external fun nativeGetScale(enginePtr: Long): Float
    private external fun nativeRender(enginePtr: Long)
    private external fun nativeGetWidth(enginePtr: Long): Int
    private external fun nativeGetHeight(enginePtr: Long): Int
    private external fun nativeGetPixels(enginePtr: Long): ByteArray
    private external fun nativeCopyPixelsToBuffer(enginePtr: Long, buffer: java.nio.ByteBuffer): Int
    private external fun nativeAttachVulkanSurface(
        enginePtr: Long,
        surface: android.view.Surface,
        width: Int,
        height: Int
    ): Boolean
    private external fun nativeDetachVulkanSurface(enginePtr: Long)
    private external fun nativePresentSurface(enginePtr: Long): Boolean
    private external fun nativeLastLoadBreakdown(enginePtr: Long): String?
    private external fun nativePresentToSurface(enginePtr: Long, surface: android.view.Surface): Boolean
    private external fun nativeScrollBy(enginePtr: Long, dx: Float, dy: Float)
    private external fun nativeBeginScrollGesture(enginePtr: Long, x: Float, y: Float)
    private external fun nativeScrollTo(enginePtr: Long, x: Float, y: Float)
    private external fun nativeGetScrollX(enginePtr: Long): Float
    private external fun nativeGetScrollY(enginePtr: Long): Float
    private external fun nativeGetMaxScrollX(enginePtr: Long): Float
    private external fun nativeGetMaxScrollY(enginePtr: Long): Float
    private external fun nativeHitTest(enginePtr: Long, x: Float, y: Float): String?
    private external fun nativeHandleClick(enginePtr: Long, x: Float, y: Float): String?
    private external fun nativeIsInputFocused(enginePtr: Long): Boolean
    private external fun nativeInsertText(enginePtr: Long, text: String)
    private external fun nativeDeleteBackward(enginePtr: Long)
    private external fun nativeSetComposingText(enginePtr: Long, text: String)
    private external fun nativeCommitText(enginePtr: Long, text: String)
    private external fun nativeFinishComposingText(enginePtr: Long)
    private external fun nativeFocusedCaret(enginePtr: Long): Int
    private external fun nativeDatalistSuggestions(enginePtr: Long): String?
    private external fun nativeChooseDatalistSuggestion(enginePtr: Long, value: String): Boolean
    private external fun nativeGetFocusedText(enginePtr: Long): String?
    private external fun nativeGetFocusedBounds(enginePtr: Long): FloatArray?
    private external fun nativeFocusedInputInfo(enginePtr: Long): String?
    private external fun nativePressEnter(enginePtr: Long): Boolean
    private external fun nativeFocusAdjacentField(enginePtr: Long, forward: Boolean): Boolean
    private external fun nativeBlur(enginePtr: Long)
    private external fun nativeNavigate(enginePtr: Long, url: String): Boolean
    private external fun nativeGetCurrentUrl(enginePtr: Long): String?
    private external fun nativeGetLastError(enginePtr: Long): String?
    private external fun nativeVideoLayers(enginePtr: Long): String?
    private external fun nativeEvaluateJs(enginePtr: Long, script: String): String?
    private external fun nativeStepTimers(enginePtr: Long, deltaMs: Long): Int
    private external fun nativeTakeScriptNavigation(enginePtr: Long): String?
    private external fun nativeTakeNewTabRequests(enginePtr: Long): String?
    private external fun nativeTakeSelectPicker(enginePtr: Long): String?
    private external fun nativeTakeFileChooser(enginePtr: Long): String?
    private external fun nativeTakeValuePicker(enginePtr: Long): String?
    private external fun nativeTakeClipboardWrite(enginePtr: Long): String?
    private external fun nativeTakeFullscreenChange(enginePtr: Long): Int
    private external fun nativeTakePrintRequest(enginePtr: Long): Boolean
    private external fun nativeTakeWakeLockChange(enginePtr: Long): Int
    private external fun nativeTakeCloseRequest(enginePtr: Long): Boolean
    private external fun nativeTakeUrlChange(enginePtr: Long): String?
    private external fun nativeHistoryStep(enginePtr: Long, delta: Int): Boolean
    private external fun nativeTakeOrientationRequest(enginePtr: Long): String?
    private external fun nativeExitFullscreen(enginePtr: Long): Boolean
    private external fun nativeTakeShareRequest(enginePtr: Long): String?
    private external fun nativeChoosePickerValue(enginePtr: Long, value: String): Boolean
    private external fun nativeCancelValuePicker(enginePtr: Long)
    private external fun nativeAddChosenFile(enginePtr: Long, name: String, mime: String, lastModifiedMs: Double, bytes: ByteArray)
    private external fun nativeFinishFileChoice(enginePtr: Long, cancelled: Boolean)
    private external fun nativeDragStart(enginePtr: Long, downX: Float, downY: Float, x: Float, y: Float): Int
    private external fun nativeDragMove(enginePtr: Long, x: Float, y: Float): Boolean
    private external fun nativeDragEnd(enginePtr: Long, x: Float, y: Float, cancelled: Boolean)
    private external fun nativeChooseSelectOptions(enginePtr: Long, chosen: String): Boolean
    private external fun nativeCancelSelectPicker(enginePtr: Long)
    /** Recommended loop delay (ms) from the VSync smooth-scroll/animation coalescer. */
    @Synchronized
    fun recommendedLoopDelayMs(): Long {
        checkOpen()
        return nativeGetRecommendedLoopDelayMs(nativePtr)
    }

    /** Returns smooth-scroll & jank telemetry JSON from `SmoothScrollCoordinator`. */
    @Synchronized
    fun smoothScrollTelemetryJson(): String? {
        checkOpen()
        return nativeGetSmoothScrollTelemetryJson(nativePtr)
    }

    /** Returns unified cross-subsystem runtime health JSON from `UnifiedRuntimeHealthHub`. */
    @Synchronized
    fun runtimeHealthJson(): String? {
        checkOpen()
        return nativeGetRuntimeHealthJson(nativePtr)
    }

    private external fun nativeHasActiveAnimations(enginePtr: Long): Boolean
    private external fun nativePrepareDeferredRealm(enginePtr: Long): Boolean
    private external fun nativeAdvanceAnimations(enginePtr: Long): Boolean
    private external fun nativeGetRecommendedLoopDelayMs(enginePtr: Long): Long
    private external fun nativeGetSmoothScrollTelemetryJson(enginePtr: Long): String?
    private external fun nativeGetRuntimeHealthJson(enginePtr: Long): String?
    private external fun nativeClearCookies(enginePtr: Long)
    private external fun nativeCookieHeader(enginePtr: Long, url: String): String?
    private external fun nativeTakeDownloadOffer(enginePtr: Long): String?
    private external fun nativeRestoreScrollOnNextLoad(enginePtr: Long, x: Float, y: Float)
    private external fun nativeBeginPinch(enginePtr: Long, x: Float, y: Float, span: Float): Boolean
    private external fun nativeUpdatePinch(enginePtr: Long, x: Float, y: Float, span: Float): Float
    private external fun nativeEndPinch(enginePtr: Long)
    private external fun nativeDoubleTapZoom(enginePtr: Long, x: Float, y: Float): Boolean
    private external fun nativeZoomState(enginePtr: Long): Float
    private external fun nativeImageAddressAt(enginePtr: Long, x: Float, y: Float): String?
    private external fun nativeSaveImage(enginePtr: Long, address: String): Boolean
    private external fun nativeSelectWordAt(enginePtr: Long, x: Float, y: Float): Boolean
    private external fun nativeDragSelectionHandle(enginePtr: Long, start: Boolean, x: Float, y: Float): Boolean
    private external fun nativeSelectAllText(enginePtr: Long)
    private external fun nativeClearTextSelection(enginePtr: Long)
    private external fun nativeSelectedText(enginePtr: Long): String?
    private external fun nativeFieldLongPress(enginePtr: Long, x: Float, y: Float): String?
    private external fun nativeFieldMenu(enginePtr: Long): String?
    private external fun nativeFieldSelectAll(enginePtr: Long): String?
    private external fun nativeFieldSelectedText(enginePtr: Long): String?
    private external fun nativeFieldCut(enginePtr: Long): String?
    private external fun nativeFieldPaste(enginePtr: Long, text: String)
    private external fun nativeFieldSetSelection(enginePtr: Long, start: Int, end: Int)
    private external fun nativeFieldSelectionRange(enginePtr: Long): Long
    private external fun nativeSelectionHandles(enginePtr: Long): String?
    private external fun nativeTakeScriptDownload(enginePtr: Long): String?
    private external fun nativeTakeScriptDownloadBytes(enginePtr: Long): ByteArray?
    private external fun nativeSetPrefersDark(enginePtr: Long, dark: Boolean)
    private external fun nativeClearStorage(enginePtr: Long)
    private external fun nativeClearImageCache(enginePtr: Long)
    private external fun nativeGetFrameMetrics(enginePtr: Long): FloatArray?
    private external fun nativeGetBlockedCount(enginePtr: Long): Long
    private external fun nativeSetAdBlockEnabled(enginePtr: Long, enabled: Boolean)
    private external fun nativeIsAdBlockEnabled(enginePtr: Long): Boolean
    private external fun nativeAddAdBlockRule(enginePtr: Long, rule: String)
    private external fun nativeResetBlockedCount(enginePtr: Long)
    private external fun nativeGetPageTitle(enginePtr: Long): String?
    private external fun nativeExportPdf(enginePtr: Long): ByteArray?
    private external fun nativeFindInPage(enginePtr: Long, query: String, matchIndex: Int): Int
    private external fun nativeExtractReaderHtml(enginePtr: Long): String?
    private external fun nativeGetPageTextSnippet(enginePtr: Long, maxLen: Int): String?
    private external fun nativeConfigure(
        enginePtr: Long,
        desktopMode: Boolean,
        httpsOnly: Boolean,
        jsEnabled: Boolean,
        forceDark: Boolean,
        doNotTrack: Boolean
    )
    private external fun nativeBeginNavPrefetch(enginePtr: Long, url: String): Long
    private external fun nativeExecuteNavPrefetch(snapshotPtr: Long, url: String): Long
    private external fun nativeCommitNavResult(enginePtr: Long, resultPtr: Long, apply: Boolean): Boolean

    companion object {
        /**
         * Compiles the script environment every page gets, for the calling thread. Run it
         * on the thread that commits pages while it is idle, so the first page skips the
         * compile.
         */
        @JvmStatic
        fun warmUpScriptEnvironment() {
            try {
                NativeLibrary.ensure()
                nativeWarmUpScriptEnvironment()
            } catch (_: UnsatisfiedLinkError) {
            } catch (_: Throwable) {
            }
        }

        @JvmStatic
        private external fun nativeWarmUpScriptEnvironment()

        @JvmStatic
        private external fun nativeSetProxy(host: String, port: Int, bypass: String)

        private var lastProxy: String? = null

        /**
         * Hands the network's proxy (Android keeps the Wi-Fi proxy setting in these system
         * properties and updates them when it changes) to the engine, so pages open on
         * networks that reach the web only through a proxy. Cheap; run before each load.
         */
        @JvmStatic
        fun applySystemProxy() {
            val host = System.getProperty("https.proxyHost") ?: System.getProperty("http.proxyHost") ?: ""
            val port = (System.getProperty("https.proxyPort") ?: System.getProperty("http.proxyPort"))?.toIntOrNull() ?: 0
            val bypass = System.getProperty("http.nonProxyHosts") ?: ""
            val key = "$host:$port|$bypass"
            if (key == lastProxy) return
            try {
                nativeSetProxy(host, port, bypass)
                lastProxy = key
            } catch (_: UnsatisfiedLinkError) {
            }
        }

        /**
         * Resolves [query] via the Rust `nirvana_net::search_engine` Chrome-header HTTP/2+zstd
         * pipeline for [providerName], returning a mobile-bounded SERP HTML string or null.
         */
        @JvmStatic
        fun fetchSearchSerpHtml(providerName: String, query: String, darkMode: Boolean = false): String? {
            return try {
                NativeLibrary.ensure()
                nativeFetchSearchSerpHtml(providerName, query, darkMode)
            } catch (_: UnsatisfiedLinkError) {
                null
            } catch (_: Throwable) {
                null
            }
        }

        @JvmStatic
        private external fun nativeFetchSearchSerpHtml(
            providerName: String,
            query: String,
            darkMode: Boolean
        ): String?

        /**
         * Queries the official Google Programmable Search JSON API (`customsearch/v1`) via
         * the Rust `nirvana_net::search_engine` dispatcher using [apiKey] and Search Engine ID [cx].
         */
        @JvmStatic
        fun fetchGoogleCustomSearchHtml(
            query: String,
            apiKey: String,
            cx: String,
            darkMode: Boolean = false
        ): String? {
            if (query.isBlank() || apiKey.isBlank() || cx.isBlank()) return null
            return try {
                NativeLibrary.ensure()
                nativeFetchGoogleCustomSearchHtml(query, apiKey, cx, darkMode)
            } catch (_: UnsatisfiedLinkError) {
                null
            } catch (_: Throwable) {
                null
            }
        }

        @JvmStatic
        private external fun nativeFetchGoogleCustomSearchHtml(
            query: String,
            apiKey: String,
            cx: String,
            darkMode: Boolean
        ): String?

        /**
         * Wraps an existing tab id without taking ownership: closing the handle keeps
         * the tab (and its page state) alive in the native session.
         */
        fun attachToTab(tabId: Long): NirvanaEngine = NirvanaEngine(tabId, false).also { it.checkHandle() }

        init {
            NativeLibrary.ensure()
            ImageCodec.install()
            JsDialogs.install()
            applySystemProxy()
        }
    }
}
