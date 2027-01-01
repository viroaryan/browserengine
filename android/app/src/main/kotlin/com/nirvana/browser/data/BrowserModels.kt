package com.nirvana.browser.data

import android.content.Context
import android.net.Uri
import com.nirvana.browser.engine.HistoryIndex
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import java.util.regex.Pattern
import androidx.core.content.edit
import androidx.core.net.toUri

/**
 * Supported search providers with badge branding, query endpoints, and home URLs.
 */
enum class SearchEngine(
    val displayName: String,
    val searchUrl: String,
    val homeUrl: String,
    val shortCode: String,
    val badgeColorHex: String,
    /** Shown under the engine's name in Settings when results come another way. */
    val note: String? = null
) {
    GOOGLE(
        "Google",
        "https://www.google.com/search?q=",
        "https://www.google.com",
        "G",
        "#191918",
        "Pure Nirvana Engine + optional Google Custom Search API"
    ),
    DUCKDUCKGO("DuckDuckGo", "https://html.duckduckgo.com/html/?q=", "https://html.duckduckgo.com/html/", "D", "#D97757"),
    BING("Bing", "https://www.bing.com/search?q=", "https://www.bing.com", "B", "#2F6F4E"),
    BRAVE("Brave", "https://search.brave.com/search?q=", "https://search.brave.com", "Br", "#C26142"),
    ECOSIA("Ecosia", "https://www.ecosia.org/search?q=", "https://www.ecosia.org", "E", "#3B7A57")
}

/**
 * Pure omnibox input classifier and URL formatter shared by UI and unit tests.
 */
object OmniboxRouter {
    /** Schemes the omnibox loads as typed; anything else with a scheme is searched. */
    private val directSchemes = listOf("http://", "https://", "data:", "file://")

    private fun hasDirectScheme(lower: String) = directSchemes.any { lower.startsWith(it) }

    private fun isLocalhost(lower: String) =
        lower == "localhost" || lower.startsWith("localhost:") || lower.startsWith("localhost/")

    fun looksLikeUrl(input: String): Boolean {
        val trimmed = input.trim()
        if (trimmed.isEmpty() || trimmed.any { it.isWhitespace() }) return false
        val lower = trimmed.lowercase()
        if (hasDirectScheme(lower) || isLocalhost(lower)) return true
        // `mailto:a@b.com`, `ftp://x.org`, `javascript:...`: another scheme, which
        // `normalizeUrl` would turn into a broken https:// address.
        if (Regex("^[a-z][a-z0-9+.-]*:(//|[^0-9/])").containsMatchIn(lower)) return false
        return isHostLike(hostOf(trimmed))
    }

    fun normalizeUrl(input: String): String {
        val trimmed = input.trim()
        val lower = trimmed.lowercase()
        return when {
            hasDirectScheme(lower) -> trimmed
            isLocalhost(lower) -> "http://$trimmed"
            else -> "https://$trimmed"
        }
    }

    /** The host of a scheme-less address: before any path, query or fragment, without a port. */
    private fun hostOf(address: String): String {
        val end = address.indexOfAny(charArrayOf('/', '?', '#')).let { if (it < 0) address.length else it }
        val authority = address.substring(0, end).substringAfterLast('@')
        if (authority.startsWith("[")) return authority.substringBefore(']') + "]"
        val colon = authority.lastIndexOf(':')
        return if (colon >= 0 && authority.substring(colon + 1).all { it.isDigit() }) authority.substring(0, colon) else authority
    }

    /**
     * A dotted name whose last label (the top-level domain) is two or more letters,
     * an IPv4 address with four parts, or a bracketed IPv6 address. `3.14`, `e.g.`,
     * `a..b` and `.hidden` are searches.
     */
    private fun isHostLike(host: String): Boolean {
        if (host.startsWith("[") && host.endsWith("]") && host.length > 2) return true
        val name = host.removeSuffix(".")
        val labels = name.split('.')
        if (labels.size < 2 || labels.any { it.isEmpty() }) return false
        if (labels.all { l -> l.all { it.isDigit() } }) {
            return labels.size == 4 && labels.all { it.length <= 3 && it.toInt() <= 255 }
        }
        val tld = labels.last()
        val tldOk = (tld.length >= 2 && tld.all { it.isLetter() }) ||
            (tld.startsWith("xn--") && tld.length > 4)
        return tldOk && labels.all { l -> l.all { it.isLetterOrDigit() || it == '-' || it == '_' } }
    }
}

/**
 * Where a page may send the whole tab (a tapped link, `location.href`, `window.open`).
 * Typed addresses go through [OmniboxRouter] instead and may open anything it accepts.
 */
object NavigationPolicy {
    private fun schemeOf(url: String): String =
        url.trim().substringBefore(':', "").lowercase().takeIf { s ->
            s.isNotEmpty() && s.first().isLetter() && s.all { it.isLetterOrDigit() || it == '+' || it == '-' || it == '.' }
        } ?: ""

    /**
     * Web pages may open web pages only. A `file:` page (one the user opened from the
     * phone's storage) may also open other local files. Nothing else: a web page that
     * could open `file:` addresses could load the app's own private files into a local
     * document, and `data:`/`javascript:` top-level navigations are how phishing and
     * script-injection pages get around the address bar.
     */
    fun pageMayNavigate(fromUrl: String, toUrl: String): Boolean = when (schemeOf(toUrl)) {
        "http", "https" -> true
        "file" -> schemeOf(fromUrl) == "file"
        else -> false
    }
}

data class HistoryStep(
    val url: String,
    val isSearchSerp: Boolean = false,
    val searchQuery: String = "",
    val cachedHtml: String? = null,
    /** Where the page was scrolled when it was left: back returns there. */
    val scrollX: Float = 0f,
    val scrollY: Float = 0f,
)

/**
 * Represents a single browser tab's navigation state and metadata.
 *
 * [nativeId] is the native tab id that owns this tab's isolated engine (DOM, JS
 * realm, cookies, storage, scroll). `0` before the native tab exists.
 */
data class BrowserTab(
    val id: Long,
    var title: String = "New Tab",
    var url: String = "",
    var isIncognito: Boolean = false,
    var isOnHome: Boolean = true,
    var isSearchSerp: Boolean = false,
    var searchQuery: String = "",
    var cachedHtml: String? = null,
    var nativeId: Long = 0L,
    val backStack: MutableList<HistoryStep> = mutableListOf(),
    val forwardStack: MutableList<HistoryStep> = mutableListOf(),
    var readerModeActive: Boolean = false,
    var desktopMode: Boolean = false,
    /** Opened by a page's window.open, so the page may close it (window.close()). */
    var openedByScript: Boolean = false
)

data class BookmarkItem(val title: String, val url: String, val createdAt: Long = System.currentTimeMillis())

data class HistoryItem(val title: String, val url: String, val visitedAt: Long = System.currentTimeMillis())

data class ShortcutItem(
    val title: String,
    val url: String,
    val iconKey: String = "globe",
    val colorHex: String = "#191918"
)

/**
 * Typed SharedPreferences facade for Chrome/Firefox-grade browser settings.
 */
class BrowserPrefs(context: Context) {
    private val prefs = context.getSharedPreferences("nirvana_prefs", Context.MODE_PRIVATE)

    var searchEngine: SearchEngine
        get() {
            val raw = prefs.getString("search_engine", SearchEngine.GOOGLE.name)
            return try {
                SearchEngine.valueOf(raw ?: SearchEngine.GOOGLE.name)
            } catch (_: Exception) {
                SearchEngine.GOOGLE
            }
        }
        set(value) = prefs.edit { putString("search_engine", value.name) }

    var smartSearchFallback: Boolean
        get() = prefs.getBoolean("smart_search_fallback", true)
        set(value) = prefs.edit { putBoolean("smart_search_fallback", value) }

    var googleCseApiKey: String
        get() = prefs.getString("google_cse_api_key", "") ?: ""
        set(value) = prefs.edit { putString("google_cse_api_key", value.trim()) }

    var googleCseCx: String
        get() = prefs.getString("google_cse_cx", "") ?: ""
        set(value) = prefs.edit { putString("google_cse_cx", value.trim()) }

    fun hasGoogleCustomSearchConfig(): Boolean =
        googleCseApiKey.isNotBlank() && googleCseCx.isNotBlank()

    var appTheme: String
        get() = prefs.getString("app_theme", com.nirvana.browser.ui.theme.BrowserTheme.DEFAULT_MODE) ?: com.nirvana.browser.ui.theme.BrowserTheme.DEFAULT_MODE
        set(value) = prefs.edit { putString("app_theme", value) }

    /** The app's accent colour (a key of [com.nirvana.browser.ui.theme.BrowserTheme.ACCENTS]). */
    var accent: String
        get() = prefs.getString("accent", com.nirvana.browser.ui.theme.BrowserTheme.DEFAULT_ACCENT)
            ?: com.nirvana.browser.ui.theme.BrowserTheme.DEFAULT_ACCENT
        set(value) = prefs.edit { putString("accent", value) }

    var forceDarkWeb: Boolean
        get() = prefs.getBoolean("force_dark_web", false)
        set(value) = prefs.edit { putBoolean("force_dark_web", value) }

    var textZoomPercent: Int
        get() = prefs.getInt("text_zoom_percent", 100).coerceIn(60, 160)
        set(value) = prefs.edit { putInt("text_zoom_percent", value.coerceIn(60, 160)) }

    var adBlockEnabled: Boolean
        get() = prefs.getBoolean("adblock_enabled", true)
        set(value) = prefs.edit { putBoolean("adblock_enabled", value) }

    var httpsOnly: Boolean
        get() = prefs.getBoolean("https_only", false)
        set(value) = prefs.edit { putBoolean("https_only", value) }

    var doNotTrack: Boolean
        get() = prefs.getBoolean("do_not_track", true)
        set(value) = prefs.edit { putBoolean("do_not_track", value) }

    var jsEnabled: Boolean
        get() = prefs.getBoolean("js_enabled", true)
        set(value) = prefs.edit { putBoolean("js_enabled", value) }

    var desktopModeDefault: Boolean
        get() = prefs.getBoolean("desktop_mode_default", false)
        set(value) = prefs.edit { putBoolean("desktop_mode_default", value) }

    var showShortcuts: Boolean
        get() = prefs.getBoolean("show_shortcuts", true)
        set(value) = prefs.edit { putBoolean("show_shortcuts", value) }

    var showBottomBar: Boolean
        get() = prefs.getBoolean("show_bottom_bar", true)
        set(value) = prefs.edit { putBoolean("show_bottom_bar", value) }

    fun getCustomAdRules(): List<String> {
        val raw = prefs.getString("custom_ad_rules", "[]") ?: "[]"
        val out = mutableListOf<String>()
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                out.add(arr.getString(i))
            }
        } catch (_: Exception) {}
        return out
    }

    fun addCustomAdRule(rule: String) {
        val cleaned = rule.trim()
        if (cleaned.isEmpty()) return
        val existing = getCustomAdRules().toMutableList()
        if (!existing.contains(cleaned)) {
            existing.add(cleaned)
            val arr = JSONArray()
            existing.forEach { arr.put(it) }
            prefs.edit { putString("custom_ad_rules", arr.toString()) }
        }
    }
}

/**
 * Persistent JSON store for Bookmarks, History, and Customizable Home Speed Dial Shortcuts.
 */
class BrowserStorage(context: Context) {
    private val prefs = context.getSharedPreferences("nirvana_storage", Context.MODE_PRIVATE)

    fun getBookmarks(): MutableList<BookmarkItem> {
        val raw = prefs.getString("bookmarks", null)
        if (raw == null) {
            val defaults = mutableListOf(
                BookmarkItem("Wikipedia", "https://en.m.wikipedia.org"),
                BookmarkItem("Hacker News", "https://news.ycombinator.com"),
                BookmarkItem("GitHub", "https://github.com"),
                BookmarkItem("DuckDuckGo", "https://html.duckduckgo.com/html/"),
                BookmarkItem("Example Domain", "https://example.com")
            )
            writeBookmarks(defaults)
            return defaults
        }
        val out = mutableListOf<BookmarkItem>()
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                val obj = arr.getJSONObject(i)
                out.add(
                    BookmarkItem(
                        obj.optString("title", "Bookmark"),
                        obj.optString("url", ""),
                        obj.optLong("createdAt", 0L)
                    )
                )
            }
        } catch (_: Exception) {}
        return out
    }

    /** Saves an edited bookmark list and re-syncs the omnibox index with it. */
    fun saveBookmarks(list: List<BookmarkItem>) {
        writeBookmarks(list)
        syncHistoryIndex()
    }

    private fun writeBookmarks(list: List<BookmarkItem>) {
        val arr = JSONArray()
        for (item in list) {
            arr.put(JSONObject().apply {
                put("title", item.title)
                put("url", item.url)
                put("createdAt", item.createdAt)
            })
        }
        prefs.edit { putString("bookmarks", arr.toString()) }
    }

    fun isBookmarked(url: String): Boolean {
        if (url.isEmpty()) return false
        return getBookmarks().any { it.url.equals(url, ignoreCase = true) }
    }

    fun toggleBookmark(title: String, url: String): Boolean {
        val list = getBookmarks()
        val existingIdx = list.indexOfFirst { it.url.equals(url, ignoreCase = true) }
        return if (existingIdx >= 0) {
            val removed = list.removeAt(existingIdx)
            writeBookmarks(list)
            HistoryIndex.setBookmark(removed.url, removed.title, false)
            false
        } else {
            val cleanTitle = title.ifBlank { url.toUri().host ?: url }
            list.add(0, BookmarkItem(cleanTitle, url))
            writeBookmarks(list)
            HistoryIndex.setBookmark(url, cleanTitle, true)
            true
        }
    }

    fun getHistory(): MutableList<HistoryItem> {
        val raw = prefs.getString("history", "[]") ?: "[]"
        val out = mutableListOf<HistoryItem>()
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                val obj = arr.getJSONObject(i)
                out.add(
                    HistoryItem(
                        obj.optString("title", "Page"),
                        obj.optString("url", ""),
                        obj.optLong("visitedAt", 0L)
                    )
                )
            }
        } catch (_: Exception) {}
        return out
    }

    fun recordHistory(title: String, url: String) {
        if (url.isEmpty() || url.startsWith("nirvana://") || url.startsWith("about:")) return
        val list = getHistory()
        list.removeAll { it.url == url }
        val displayTitle = title.ifBlank { url.toUri().host ?: url }
        list.add(0, HistoryItem(displayTitle, url))
        val trimmed = if (list.size > 300) list.subList(0, 300) else list
        writeHistory(trimmed)
        HistoryIndex.recordVisit(url, displayTitle)
    }

    /** Saves an edited history list and re-syncs the omnibox index with it. */
    fun saveHistory(list: List<HistoryItem>) {
        writeHistory(list)
        syncHistoryIndex()
    }

    private fun writeHistory(list: List<HistoryItem>) {
        val arr = JSONArray()
        for (item in list) {
            arr.put(JSONObject().apply {
                put("title", item.title)
                put("url", item.url)
                put("visitedAt", item.visitedAt)
            })
        }
        prefs.edit { putString("history", arr.toString()) }
    }

    fun clearHistory() {
        prefs.edit { putString("history", "[]") }
        HistoryIndex.clearHistory()
    }

    /** Loads the stored history and bookmarks into the engine's omnibox index. */
    fun syncHistoryIndex() {
        HistoryIndex.rebuild(
            getHistory().map { Triple(it.url, it.title, it.visitedAt) },
            getBookmarks().map { Triple(it.url, it.title, it.createdAt) }
        )
    }

    fun getShortcuts(): MutableList<ShortcutItem> {
        val raw = prefs.getString("shortcuts_v2", null)
        if (raw == null) {
            val defaults = defaultShortcuts()
            saveShortcuts(defaults)
            return defaults
        }
        val out = mutableListOf<ShortcutItem>()
        try {
            val arr = JSONArray(raw)
            for (i in 0 until arr.length()) {
                val obj = arr.getJSONObject(i)
                val url = obj.optString("url", "https://example.com")
                out.add(
                    ShortcutItem(
                        obj.optString("title", "Site"),
                        url,
                        obj.optString("iconKey", inferIconKey(url)),
                        obj.optString("colorHex", "#191918")
                    )
                )
            }
        } catch (_: Exception) {}
        return if (out.isEmpty()) defaultShortcuts() else out
    }

    fun saveShortcuts(items: List<ShortcutItem>) {
        val arr = JSONArray()
        for (item in items) {
            arr.put(JSONObject().apply {
                put("title", item.title)
                put("url", item.url)
                put("iconKey", item.iconKey)
                put("colorHex", item.colorHex)
            })
        }
        prefs.edit { putString("shortcuts_v2", arr.toString()) }
    }

    fun inferIconKey(url: String): String = when {
        url.contains("google.", true) -> "google"
        url.contains("wikipedia.", true) -> "wiki"
        url.contains("ycombinator.", true) -> "hn"
        url.contains("github.", true) -> "github"
        url.contains("youtube.", true) || url.contains("youtu.be", true) -> "youtube"
        url.contains("reddit.", true) -> "reddit"
        url.contains("duckduckgo.", true) -> "ddg"
        url.contains("claude.ai", true) || url.contains("anthropic.", true) -> "claude"
        else -> "globe"
    }

    private fun defaultShortcuts() = mutableListOf(
        ShortcutItem("Google", "https://www.google.com", "google", "#4285F4"),
        ShortcutItem("YouTube", "https://www.youtube.com", "youtube", "#FF0000"),
        ShortcutItem("Wikipedia", "https://en.m.wikipedia.org", "wiki", "#18223A"),
        ShortcutItem("GitHub", "https://github.com", "github", "#181717"),
        ShortcutItem("Reddit", "https://www.reddit.com", "reddit", "#FF4500"),
        ShortcutItem("Hacker News", "https://news.ycombinator.com", "hn", "#FF6600"),
        ShortcutItem("DuckDuckGo", "https://html.duckduckgo.com/html/", "ddg", "#DE5833")
    )
}

data class SerpResultItem(
    val title: String,
    val url: String,
    val displayUrl: String,
    val snippet: String
)

/**
 * Provides Chrome-grade autocomplete search suggestions and reliable SSR Search Results formatting
 * when strict JS-challenge walls (Google enablejs / Brave 429 / Ecosia 403) block direct SERP HTML.
 */
object SmartSearchService {

    private const val UA = "Mozilla/5.0 (Android 14; Mobile; rv:132.0) Gecko/132.0 Firefox/132.0"

    /**
     * Fetches instant OpenSearch type-ahead suggestions as the user types in the Omnibox.
     */
    fun fetchSuggestions(query: String): List<String> {
        val trimmed = query.trim()
        if (trimmed.length < 2) return emptyList()
        return try {
            val encoded = URLEncoder.encode(trimmed, "UTF-8")
            val endpoint = "https://suggestqueries.google.com/complete/search?client=firefox&q=$encoded"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 2500
                readTimeout = 2500
                setRequestProperty("User-Agent", UA)
            }
            if (conn.responseCode == 200) {
                val text = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val root = JSONArray(text)
                val items = root.optJSONArray(1) ?: return emptyList()
                val res = mutableListOf<String>()
                for (i in 0 until items.length().coerceAtMost(6)) {
                    val s = items.optString(i).trim()
                    if (s.isNotEmpty()) res.add(s)
                }
                res
            } else {
                emptyList()
            }
        } catch (_: Exception) {
            emptyList()
        }
    }

    /**
     * Unwraps redirect/proxy search links (e.g. DuckDuckGo //duckduckgo.com/l/?uddg=...) into real URLs.
     */
    /**
     * The result address in a DuckDuckGo click-through link (`duckduckgo.com/l/?uddg=...`),
     * when the link really is DuckDuckGo's and the target is an http(s) page. Any other
     * page that merely mentions that path, or a `javascript:`/`file:` target, stays as is.
     */
    internal fun duckDuckGoTarget(url: String): String? {
        val uri = try { java.net.URI(url) } catch (_: Exception) { return null }
        val host = uri.host?.lowercase() ?: return null
        if (uri.scheme?.lowercase() !in setOf("http", "https")) return null
        if (host != "duckduckgo.com" && !host.endsWith(".duckduckgo.com")) return null
        if (uri.path?.startsWith("/l/") != true) return null
        val raw = uri.rawQuery?.split('&')?.firstOrNull { it.startsWith("uddg=") }?.removePrefix("uddg=") ?: return null
        val target = try { java.net.URLDecoder.decode(raw, "UTF-8") } catch (_: Exception) { return null }
        val lower = target.lowercase()
        return target.takeIf { lower.startsWith("http://") || lower.startsWith("https://") }
    }

    fun unwrapSearchUrl(rawUrl: String): String {
        var fixed = rawUrl.trim()
        if (fixed.startsWith("//")) {
            fixed = "https:$fixed"
        }
        return duckDuckGoTarget(fixed) ?: fixed
    }

    /**
     * Detects whether a loaded search page hit a JS-challenge or anti-bot wall rather than real results.
     */
    /** Below this much visible text a google.com page holds no results (a bare shell). */
    const val GOOGLE_EMPTY_PAGE_CHARS = 40

    fun isSearchWallOrEmpty(engine: SearchEngine, loadedUrl: String, pageText: String): Boolean {
        if (loadedUrl.contains("/enablejs") ||
            loadedUrl.contains("google.com/sorry") ||
            loadedUrl.contains("httpservice/retry")
        ) {
            return true
        }
        val lower = pageText.lowercase()
        // Startpage's proof-of-work check finishes by itself in a few seconds.
        if (loadedUrl.contains("startpage.com") && lower.contains("verifying your request")) {
            return false
        }
        if (lower.contains("please click here if you are not redirected") ||
            lower.contains("having trouble accessing google") ||
            lower.contains("enable javascript") ||
            lower.contains("turn on javascript") ||
            lower.contains("unusual traffic") ||
            lower.contains("are you a robot") ||
            lower.contains("just a moment...") ||
            lower.contains("verify you are human")
        ) {
            return true
        }
        return when (engine) {
            // Only a page with next to no text: the app reads at most 512 characters, so a
            // longer bar ruled out every real results page.
            SearchEngine.GOOGLE -> loadedUrl.contains("google.") && pageText.trim().length < GOOGLE_EMPTY_PAGE_CHARS
            SearchEngine.BRAVE, SearchEngine.ECOSIA -> pageText.trim().length < 220 || lower.contains("429") || lower.contains("403 forbidden")
            else -> false
        }
    }

    /** Where a results page's links came from, named honestly on the page. */
    enum class ResultSource(val label: String) {
        GOOGLE("Google"),
        STARTPAGE("Startpage (Google Index)"),
        BRAVE("Brave"),
        BING("Bing"),
        DUCKDUCKGO("DuckDuckGo"),
        ECOSIA("Ecosia")
    }

    /**
     * Fetches official Google Programmable Search JSON API results (`customsearch/v1`), preferring
     * the native Rust HTTP/2 client and falling back cleanly to JVM HttpURLConnection.
     */
    fun fetchGoogleCustomSearchSerpHtml(
        query: String,
        apiKey: String,
        cx: String,
        darkMode: Boolean = false
    ): String? {
        if (query.isBlank() || apiKey.isBlank() || cx.isBlank()) return null
        val nativeHtml = try {
            com.nirvana.browser.engine.NirvanaEngine.fetchGoogleCustomSearchHtml(
                query,
                apiKey,
                cx,
                darkMode
            )
        } catch (_: Throwable) {
            null
        }
        if (!nativeHtml.isNullOrBlank()) {
            return nativeHtml
        }
        return try {
            val encodedQ = URLEncoder.encode(query.trim(), "UTF-8")
            val encodedKey = URLEncoder.encode(apiKey.trim(), "UTF-8")
            val encodedCx = URLEncoder.encode(cx.trim(), "UTF-8")
            val endpoint = "https://www.googleapis.com/customsearch/v1?key=$encodedKey&cx=$encodedCx&q=$encodedQ&num=10"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 5000
                readTimeout = 5000
                setRequestProperty("Accept", "application/json")
            }
            if (conn.responseCode in 200..299) {
                val json = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val items = parseGoogleCustomSearchJson(json)
                if (items.isNotEmpty()) {
                    buildResultsPageHtml(query, SearchEngine.GOOGLE, items, ResultSource.GOOGLE)
                } else {
                    null
                }
            } else {
                null
            }
        } catch (_: Throwable) {
            null
        }
    }

    internal fun parseGoogleCustomSearchJson(rawJson: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        if (rawJson.contains("\"error\"")) return list
        val itemsIdx = rawJson.indexOf("\"items\"")
        if (itemsIdx < 0) return list
        val arrStart = rawJson.indexOf('[', itemsIdx)
        if (arrStart < 0) return list

        var pos = arrStart + 1
        while (pos < rawJson.length && list.size < 12) {
            val objStart = rawJson.indexOf('{', pos)
            if (objStart < 0) break
            var depth = 0
            var inStr = false
            var escaped = false
            var objEnd = -1
            var i = objStart
            while (i < rawJson.length) {
                val c = rawJson[i]
                if (inStr) {
                    if (escaped) {
                        escaped = false
                    } else if (c == '\\') {
                        escaped = true
                    } else if (c == '"') {
                        inStr = false
                    }
                } else {
                    when (c) {
                        '"' -> inStr = true
                        '{' -> depth++
                        '}' -> {
                            depth--
                            if (depth == 0) {
                                objEnd = i
                                break
                            }
                        }
                    }
                }
                i++
            }
            if (objEnd < 0) break
            val block = rawJson.substring(objStart, objEnd + 1)
            val title = cleanTagText(extractJsonStringField(block, "title"))
            val link = extractJsonStringField(block, "link").trim()
            val disp = extractJsonStringField(block, "displayLink").trim().ifEmpty { link }
            val snippet = cleanTagText(extractJsonStringField(block, "snippet"))
            if (title.isNotEmpty() && (link.startsWith("https://") || link.startsWith("http://"))) {
                list.add(SerpResultItem(title, link, disp, snippet))
            }
            pos = objEnd + 1
        }
        return list
    }

    private fun extractJsonStringField(jsonObj: String, key: String): String {
        val needle = "\"$key\""
        var from = 0
        while (from < jsonObj.length) {
            val kIdx = jsonObj.indexOf(needle, from)
            if (kIdx < 0) return ""
            var p = kIdx + needle.length
            while (p < jsonObj.length && jsonObj[p].isWhitespace()) p++
            if (p >= jsonObj.length || jsonObj[p] != ':') {
                from = p
                continue
            }
            p++
            while (p < jsonObj.length && jsonObj[p].isWhitespace()) p++
            if (p >= jsonObj.length || jsonObj[p] != '"') {
                return ""
            }
            p++
            val sb = StringBuilder()
            var esc = false
            while (p < jsonObj.length) {
                val c = jsonObj[p]
                if (esc) {
                    when (c) {
                        'n' -> sb.append(' ')
                        'r', 't' -> sb.append(' ')
                        '\\', '"', '/' -> sb.append(c)
                        else -> sb.append(c)
                    }
                    esc = false
                } else if (c == '\\') {
                    esc = true
                } else if (c == '"') {
                    return sb.toString()
                } else {
                    sb.append(c)
                }
                p++
            }
            return sb.toString()
        }
        return ""
    }

    /**
     * Returns true when a rendered SERP HTML document represents an unavailable/blocked engine
     * screen rather than usable search results.
     */
    fun isUnavailableSerpHtml(html: String?): Boolean {
        if (html.isNullOrBlank()) return true
        return html.contains("data-nirvana-unavailable=\"1\"") ||
            html.contains("No results returned from") ||
            html.contains("could not complete this search")
    }

    /**
     * Resolves a search query strictly through the user's selected [activeEngine] without
     * silently hijacking Google/Brave/Ecosia queries with DuckDuckGo.
     *
     * Prefers the Rust `nirvana_net::search_engine` HTTP/2+zstd+Chrome-headers pipeline,
     * falling back to dedicated per-provider JVM extractors when native isn't loaded.
     */
    fun fetchFormattedChromeSerpHtml(
        query: String,
        activeEngine: SearchEngine,
        darkMode: Boolean = false
    ): String {
        val nativeHtml = try {
            com.nirvana.browser.engine.NirvanaEngine.fetchSearchSerpHtml(activeEngine.name, query, darkMode)
        } catch (_: Throwable) {
            null
        }
        if (!nativeHtml.isNullOrBlank()) {
            return nativeHtml
        }
        return when (activeEngine) {
            SearchEngine.GOOGLE -> {
                val googleItems = fetchGoogleMobileSsrResults(query)
                if (googleItems.isNotEmpty()) {
                    buildResultsPageHtml(query, activeEngine, googleItems, ResultSource.GOOGLE)
                } else {
                    val spItems = fetchStartpageSsrResults(query)
                    buildResultsPageHtml(query, activeEngine, spItems, ResultSource.STARTPAGE)
                }
            }
            SearchEngine.BRAVE -> {
                val items = fetchBraveSsrResults(query)
                buildResultsPageHtml(query, activeEngine, items, ResultSource.BRAVE)
            }
            SearchEngine.BING -> {
                val items = fetchBingSsrResults(query)
                buildResultsPageHtml(query, activeEngine, items, ResultSource.BING)
            }
            SearchEngine.ECOSIA -> {
                val items = fetchEcosiaSsrResults(query)
                buildResultsPageHtml(query, activeEngine, items, ResultSource.ECOSIA)
            }
            SearchEngine.DUCKDUCKGO -> {
                val items = fetchDuckDuckGoSsrResults(query)
                buildResultsPageHtml(query, activeEngine, items, ResultSource.DUCKDUCKGO)
            }
        }
    }

    /** Page markup for [fetchFormattedChromeSerpHtml]; separate so it can be tested offline. */
    internal fun buildResultsPageHtml(
        query: String,
        activeEngine: SearchEngine,
        results: List<SerpResultItem>,
        source: ResultSource
    ): String {
        val q = escapeHtml(query)
        val enc = URLEncoder.encode(query, "UTF-8")

        val note = when {
            results.isEmpty() -> ""
            source == ResultSource.GOOGLE -> "Google Search results"
            source == ResultSource.STARTPAGE && activeEngine == SearchEngine.GOOGLE ->
                "Google Search results via Startpage (Google index)"
            else -> "Results from ${source.label}"
        }

        val switcherLinks = SearchEngine.values()
            .filter { it != activeEngine }
            .joinToString(" ") { alt ->
                val altUrl = alt.searchUrl + enc
                "<a class=\"alt-pill\" href=\"${escapeHtml(altUrl)}\">Try ${escapeHtml(alt.displayName)}</a>"
            }

        val body = if (results.isEmpty()) {
            """
            <div class="empty">
              <div class="empty-t">No results returned from ${escapeHtml(activeEngine.displayName)} for "$q"</div>
              <div class="empty-s">${escapeHtml(activeEngine.displayName)} blocked or returned an empty page. Open directly or choose another engine below:</div>
              <a class="pill" href="${escapeHtml(activeEngine.searchUrl + enc)}">Open ${escapeHtml(activeEngine.displayName)} directly</a>
              <div class="alt-row">$switcherLinks</div>
            </div>
            """.trimIndent()
        } else {
            results.joinToString("\n") { item -> resultHtml(item) }
        }

        val sourceLink = when (source) {
            ResultSource.GOOGLE -> "https://www.google.com/search?q=$enc"
            ResultSource.STARTPAGE -> "https://www.startpage.com/sp/search?query=$enc"
            ResultSource.BRAVE -> "https://search.brave.com/search?q=$enc"
            ResultSource.BING -> "https://www.bing.com/search?q=$enc"
            ResultSource.ECOSIA -> "https://www.ecosia.org/search?q=$enc"
            ResultSource.DUCKDUCKGO -> "https://html.duckduckgo.com/html/?q=$enc"
        }

        return """
        <!DOCTYPE html>
        <html>
        <head>
        <meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=5">
        <title>$q - ${escapeHtml(activeEngine.displayName)}</title>
        <style>
          * { box-sizing: border-box; max-width: 100%; }
          html, body { margin: 0; padding: 0; width: 100%; max-width: 100vw; overflow-x: hidden; overflow-wrap: anywhere; word-wrap: break-word; background: #FFFFFF; color: #1F1F1F; font-family: Roboto, Arial, sans-serif; font-size: 14px; }
          a { text-decoration: none; overflow-wrap: anywhere; }
          .top { width: 100%; padding: 12px 16px 0 16px; border-bottom: 1px solid #EBEBEB; }
          .q { display: flex; align-items: center; height: 44px; width: 100%; padding: 0 16px; border-radius: 22px; background: #F1F3F4; color: #1F1F1F; font-size: 16px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
          .tabs { display: flex; margin-top: 6px; overflow-x: auto; }
          .tab { padding: 12px 12px 10px 12px; color: #5F6368; font-size: 14px; white-space: nowrap; }
          .tab.on { color: #1F1F1F; border-bottom: 3px solid #1F1F1F; padding-bottom: 7px; }
          .note { color: #70757A; font-size: 12px; line-height: 17px; padding: 12px 16px 2px 16px; }
          .r { padding: 14px 16px 16px 16px; border-bottom: 1px solid #F1F3F4; width: 100%; }
          .site { display: flex; align-items: center; margin-bottom: 8px; min-width: 0; }
          .fav { width: 28px; height: 28px; flex-shrink: 0; border-radius: 14px; background: #F1F3F4; border: 1px solid #E8EAED; display: flex; align-items: center; justify-content: center; margin-right: 12px; }
          .fav img { width: 18px; height: 18px; }
          .sn { color: #1F1F1F; font-size: 14px; line-height: 20px; }
          .crumb { color: #4D5156; font-size: 12px; line-height: 18px; overflow-wrap: anywhere; }
          .t { color: #1A0DAB; font-size: 19px; line-height: 25px; display: inline-block; overflow-wrap: anywhere; }
          .s { color: #474747; font-size: 14px; line-height: 22px; margin: 6px 0 0 0; overflow-wrap: anywhere; }
          .more { padding: 20px 16px 28px 16px; }
          .pill { display: block; text-align: center; padding: 12px; border-radius: 22px; background: #F1F3F4; color: #1F1F1F; font-size: 14px; }
          .alt-row { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 14px; }
          .alt-pill { display: inline-block; padding: 8px 14px; border-radius: 18px; background: #F1F3F4; color: #1F1F1F; font-size: 13px; }
          .empty { padding: 32px 16px; }
          .empty-t { font-size: 18px; line-height: 24px; color: #1F1F1F; }
          .empty-s { font-size: 14px; line-height: 21px; color: #474747; margin: 8px 0 20px 0; }
        </style>
        </head>
        <body>
          <div class="top">
            <div class="q">$q</div>
            <div class="tabs">
              <span class="tab on">All</span>
              <a class="tab" href="$sourceLink">More on ${escapeHtml(source.label)}</a>
            </div>
          </div>
          ${if (note.isNotEmpty()) "<div class=\"note\">$note</div>" else ""}
          $body
          ${if (results.isNotEmpty()) "<div class=\"more\"><a class=\"pill\" href=\"$sourceLink\">Open in ${escapeHtml(source.label)}</a></div>" else ""}
        </body>
        </html>
        """.trimIndent()
    }

    private fun resultHtml(item: SerpResultItem): String {
        val uri = try { item.url.toUri() } catch (_: Exception) { null }
        val host = uri?.host.orEmpty()
        val bareHost = host.removePrefix("www.").removePrefix("m.")
        val segments = uri?.pathSegments.orEmpty().filter { it.isNotBlank() }.take(2)
        val crumb = buildString {
            append(uri?.scheme ?: "https").append("://").append(host.ifEmpty { item.displayUrl })
            for (seg in segments) {
                append(" › ").append(Uri.decode(seg).take(28))
            }
        }
        val icon = if (bareHost.isNotEmpty()) {
            "<img src=\"https://external-content.duckduckgo.com/ip3/${escapeHtml(host)}.ico\" alt=\"\">"
        } else ""
        val snippet = if (item.snippet.isNotBlank()) "<p class=\"s\">${escapeHtml(item.snippet)}</p>" else ""
        return """
            <div class="r">
              <div class="site">
                <div class="fav">$icon</div>
                <div><div class="sn">${escapeHtml(bareHost.ifEmpty { item.displayUrl })}</div><div class="crumb">${escapeHtml(crumb)}</div></div>
              </div>
              <a class="t" href="${escapeHtml(item.url)}">${escapeHtml(item.title)}</a>
              $snippet
            </div>
        """.trimIndent()
    }

    private fun fetchGoogleMobileSsrResults(query: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        try {
            val encoded = URLEncoder.encode(query, "UTF-8")
            val endpoint = "https://www.google.com/search?gbv=1&hl=en&q=$encoded"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 4500
                readTimeout = 4500
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "text/html,application/xhtml+xml,*/*")
                setRequestProperty("Accept-Language", "en-US,en;q=0.9")
            }
            if (conn.responseCode == 200) {
                val html = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val linkPattern = Pattern.compile(
                    "<a[^>]*href=\"/url\\?q=(https?://[^&\"]+)[^\"]*\"[^>]*>(.*?)</a>",
                    Pattern.DOTALL
                )
                val m = linkPattern.matcher(html)
                val seen = HashSet<String>()
                while (m.find() && list.size < 12) {
                    val decoded = try { java.net.URLDecoder.decode(m.group(1) ?: "", "UTF-8") } catch (_: Exception) { "" }
                    if (decoded.startsWith("http") && !decoded.contains("google.") && seen.add(decoded)) {
                        val title = cleanTagText(m.group(2) ?: "")
                        if (title.length >= 3) {
                            val host = try { Uri.parse(decoded).host ?: decoded } catch (_: Exception) { decoded }
                            list.add(SerpResultItem(title, decoded, host, ""))
                        }
                    }
                }
            }
        } catch (_: Exception) {}
        return list
    }

    private fun fetchStartpageSsrResults(query: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        try {
            val encoded = URLEncoder.encode(query, "UTF-8")
            val endpoint = "https://www.startpage.com/sp/search?query=$encoded"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 4500
                readTimeout = 4500
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "text/html,application/xhtml+xml,*/*")
            }
            if (conn.responseCode == 200) {
                val html = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val linkPattern = Pattern.compile(
                    "<a[^>]*class=\"[^\"]*result-link[^\"]*\"[^>]*href=\"(https?://[^\"]+)\"[^>]*>(.*?)</a>",
                    Pattern.DOTALL
                )
                val m = linkPattern.matcher(html)
                val seen = HashSet<String>()
                while (m.find() && list.size < 12) {
                    val url = decodeHtmlBasic(m.group(1) ?: "")
                    val title = cleanTagText(m.group(2) ?: "")
                    if (title.isNotEmpty() && url.startsWith("http") && seen.add(url)) {
                        val host = try { url.toUri().host ?: url } catch (_: Exception) { url }
                        list.add(SerpResultItem(title, url, host, ""))
                    }
                }
            }
        } catch (_: Exception) {}
        return list
    }

    private fun fetchBraveSsrResults(query: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        try {
            val encoded = URLEncoder.encode(query, "UTF-8")
            val endpoint = "https://search.brave.com/search?q=$encoded"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 4500
                readTimeout = 4500
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "text/html,application/xhtml+xml,*/*")
            }
            if (conn.responseCode == 200) {
                val html = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val linkPattern = Pattern.compile(
                    "<a[^>]*class=\"[^\"]*heading-serpresult[^\"]*\"[^>]*href=\"(https?://[^\"]+)\"[^>]*>(.*?)</a>",
                    Pattern.DOTALL
                )
                val m = linkPattern.matcher(html)
                val seen = HashSet<String>()
                while (m.find() && list.size < 12) {
                    val url = decodeHtmlBasic(m.group(1) ?: "")
                    val title = cleanTagText(m.group(2) ?: "")
                    if (title.isNotEmpty() && url.startsWith("http") && seen.add(url)) {
                        val host = try { url.toUri().host ?: url } catch (_: Exception) { url }
                        list.add(SerpResultItem(title, url, host, ""))
                    }
                }
            }
        } catch (_: Exception) {}
        return list
    }

    private fun fetchEcosiaSsrResults(query: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        try {
            val encoded = URLEncoder.encode(query, "UTF-8")
            val endpoint = "https://www.ecosia.org/search?q=$encoded"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 4500
                readTimeout = 4500
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "text/html,application/xhtml+xml,*/*")
            }
            if (conn.responseCode == 200) {
                val html = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val linkPattern = Pattern.compile(
                    "<a[^>]*data-test-id=\"result-link\"[^>]*href=\"(https?://[^\"]+)\"[^>]*>(.*?)</a>",
                    Pattern.DOTALL
                )
                val m = linkPattern.matcher(html)
                val seen = HashSet<String>()
                while (m.find() && list.size < 12) {
                    val url = decodeHtmlBasic(m.group(1) ?: "")
                    val title = cleanTagText(m.group(2) ?: "")
                    if (title.isNotEmpty() && url.startsWith("http") && seen.add(url)) {
                        val host = try { url.toUri().host ?: url } catch (_: Exception) { url }
                        list.add(SerpResultItem(title, url, host, ""))
                    }
                }
            }
        } catch (_: Exception) {}
        return list
    }

    private fun fetchDuckDuckGoSsrResults(query: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        try {
            val encoded = URLEncoder.encode(query, "UTF-8")
            val endpoint = "https://html.duckduckgo.com/html/?q=$encoded"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 4500
                readTimeout = 4500
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "text/html,application/xhtml+xml,*/*")
                setRequestProperty("Accept-Language", "en-US,en;q=0.9")
            }
            if (conn.responseCode == 200) {
                val html = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val blockPattern = Pattern.compile(
                    "<a[^>]*class=\"[^\"]*result__a[^\"]*\"[^>]*href=\"([^\"]+)\"[^>]*>(.*?)</a>(.*?)(?=<a[^>]*class=\"[^\"]*result__a|\\z)",
                    Pattern.DOTALL
                )
                val snippetPattern = Pattern.compile(
                    "class=\"[^\"]*result__snippet[^\"]*\"[^>]*>(.*?)</(?:a|div|span)>",
                    Pattern.DOTALL
                )
                val matcher = blockPattern.matcher(html)
                while (matcher.find() && list.size < 12) {
                    val rawHref = decodeHtmlBasic(matcher.group(1) ?: "")
                    val url = unwrapSearchUrl(rawHref)
                    val title = cleanTagText(matcher.group(2) ?: "")
                    val tail = matcher.group(3) ?: ""
                    val sm = snippetPattern.matcher(tail)
                    val snippet = if (sm.find()) cleanTagText(sm.group(1) ?: "") else ""
                    val displayUrl = try {
                        val u = url.toUri()
                        val host = u.host ?: url
                        val path = u.path?.takeIf { it.length > 1 }?.take(36) ?: ""
                        "$host$path"
                    } catch (_: Exception) {
                        url
                    }
                    if (title.isNotEmpty() && url.startsWith("http")) {
                        list.add(SerpResultItem(title, url, displayUrl, snippet))
                    }
                }
            }
        } catch (_: Exception) {}
        return list
    }

    internal fun unwrapBingRedirectUrl(rawUrl: String): String {
        if (!rawUrl.contains("bing.com/ck/a")) return rawUrl
        return try {
            val uParam = rawUrl.toUri().getQueryParameter("u") ?: return rawUrl
            if (uParam.startsWith("a1") && uParam.length > 2) {
                val b64 = uParam.substring(2)
                val decoded = String(
                    android.util.Base64.decode(b64, android.util.Base64.URL_SAFE or android.util.Base64.NO_PADDING),
                    Charsets.UTF_8
                )
                if (decoded.startsWith("http://") || decoded.startsWith("https://")) decoded else rawUrl
            } else {
                rawUrl
            }
        } catch (_: Exception) {
            rawUrl
        }
    }

    private fun fetchBingSsrResults(query: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        try {
            val encoded = URLEncoder.encode(query, "UTF-8")
            val endpoint = "https://www.bing.com/search?q=$encoded"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 4500
                readTimeout = 4500
                setRequestProperty("User-Agent", UA)
                setRequestProperty("Accept", "text/html,application/xhtml+xml,*/*")
                setRequestProperty("Accept-Language", "en-US,en;q=0.9")
            }
            if (conn.responseCode == 200) {
                val html = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val algoPattern = Pattern.compile(
                    "<li[^>]*class=\"[^\"]*b_algo[^\"]*\"[^>]*>(.*?)</li>",
                    Pattern.DOTALL
                )
                val linkPattern = Pattern.compile("<h2[^>]*>.*?<a[^>]*href=\"([^\"]+)\"[^>]*>(.*?)</a>.*?</h2>", Pattern.DOTALL)
                val pPattern = Pattern.compile("<p[^>]*>(.*?)</p>", Pattern.DOTALL)
                val algoMatcher = algoPattern.matcher(html)
                while (algoMatcher.find() && list.size < 10) {
                    val block = algoMatcher.group(1) ?: continue
                    val lm = linkPattern.matcher(block)
                    if (!lm.find()) continue
                    val rawHref = decodeHtmlBasic(lm.group(1) ?: "")
                    val href = unwrapBingRedirectUrl(rawHref)
                    val title = cleanTagText(lm.group(2) ?: "")
                    val pm = pPattern.matcher(block)
                    val snippet = if (pm.find()) cleanTagText(pm.group(1) ?: "") else ""
                    if (title.isNotEmpty() && href.startsWith("http")) {
                        val disp = try { href.toUri().host ?: href } catch (_: Exception) { href }
                        list.add(SerpResultItem(title, href, disp, snippet))
                    }
                }
            }
        } catch (_: Exception) {}
        return list
    }

    private fun fetchWikipediaFallbackResults(query: String): List<SerpResultItem> {
        val list = mutableListOf<SerpResultItem>()
        try {
            val encoded = URLEncoder.encode(query, "UTF-8")
            val endpoint = "https://en.wikipedia.org/w/api.php?action=opensearch&search=$encoded&limit=8&namespace=0&format=json"
            val conn = (URL(endpoint).openConnection() as HttpURLConnection).apply {
                connectTimeout = 4000
                readTimeout = 4000
                setRequestProperty("User-Agent", "NirvanaBrowser/1.0 (https://nirvana.local)")
                setRequestProperty("Accept", "application/json")
            }
            if (conn.responseCode == 200) {
                val json = BufferedReader(InputStreamReader(conn.inputStream, "UTF-8")).use { it.readText() }
                val root = JSONArray(json)
                val titles = root.optJSONArray(1) ?: return list
                val descs = root.optJSONArray(2)
                val urls = root.optJSONArray(3) ?: return list
                val count = minOf(titles.length(), urls.length(), 8)
                for (i in 0 until count) {
                    val title = titles.optString(i).trim()
                    val url = urls.optString(i).trim()
                    val desc = descs?.optString(i)?.trim().orEmpty()
                    if (title.isNotEmpty() && url.startsWith("http")) {
                        val mobileUrl = url.replace("https://en.wikipedia.org/", "https://en.m.wikipedia.org/")
                        list.add(SerpResultItem(title, mobileUrl, "en.m.wikipedia.org", desc))
                    }
                }
            }
        } catch (_: Exception) {}
        return list
    }

    private val inlineTag = Regex("</?(?:b|strong|em|i|u|span|mark|small|wbr|abbr|code)(?:\\s[^>]*)?>", RegexOption.IGNORE_CASE)
    private val anyTag = Regex("<[^>]+>")

    /** Visible text of an HTML fragment: inline tags vanish, other tags become spaces. */
    internal fun cleanTagText(raw: String): String {
        val noTags = raw.replace(inlineTag, "").replace(anyTag, " ")
        return decodeHtmlBasic(noTags).replace(Regex("\\s+"), " ").trim()
    }

    private val numericEntity = Regex("&#(x[0-9a-fA-F]+|[0-9]+);")

    internal fun decodeHtmlBasic(input: String): String {
        val named = input
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&ndash;", "–")
            .replace("&mdash;", "—")
            .replace("&hellip;", "…")
            .replace("&rsquo;", "’")
            .replace("&lsquo;", "‘")
            .replace("&rdquo;", "”")
            .replace("&ldquo;", "“")
            .replace("&middot;", "·")
            .replace("&nbsp;", " ")
        val numeric = numericEntity.replace(named) { m ->
            val v = m.groupValues[1]
            val code = if (v.startsWith("x") || v.startsWith("X")) v.substring(1).toIntOrNull(16) else v.toIntOrNull()
            if (code != null && code in 1..0x10FFFF && Character.isValidCodePoint(code)) String(Character.toChars(code)) else m.value
        }
        // `&amp;` last so `&amp;lt;` stays the literal text "&lt;".
        return numeric.replace("&amp;", "&")
    }

    private fun escapeHtml(input: String): String {
        val sb = StringBuilder(input.length)
        for (c in input) {
            when (c) {
                '<' -> sb.append("&lt;")
                '>' -> sb.append("&gt;")
                '&' -> sb.append("&amp;")
                '"' -> sb.append("&quot;")
                else -> sb.append(c)
            }
        }
        return sb.toString()
    }
}
