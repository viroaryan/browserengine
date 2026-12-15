package com.nirvana.browser.data

import android.content.Context
import android.net.Uri
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.InputStreamReader
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import java.util.regex.Pattern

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
    // google.com answers new browser engines with a CAPTCHA, so Google's results come
    // through Startpage, which serves them under its agreement with Google.
    GOOGLE(
        "Google",
        "https://www.startpage.com/sp/search?query=",
        "https://www.google.com",
        "G",
        "#191918",
        "Google results, served through Startpage"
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
    fun looksLikeUrl(input: String): Boolean {
        val trimmed = input.trim()
        if (trimmed.isEmpty() || trimmed.contains(" ")) return false
        val lower = trimmed.lowercase()
        if (lower.startsWith("http://") ||
            lower.startsWith("https://") ||
            lower.startsWith("data:") ||
            lower.startsWith("file://")
        ) {
            return true
        }
        if (lower == "localhost" || lower.startsWith("localhost:") || lower.startsWith("localhost/")) {
            return true
        }
        val dotIdx = trimmed.indexOf('.')
        return dotIdx > 0 && dotIdx < trimmed.length - 1
    }

    fun normalizeUrl(input: String): String {
        val trimmed = input.trim()
        val lower = trimmed.lowercase()
        return when {
            lower.startsWith("http://") ||
                lower.startsWith("https://") ||
                lower.startsWith("data:") ||
                lower.startsWith("file://") -> trimmed
            lower == "localhost" || lower.startsWith("localhost:") || lower.startsWith("localhost/") ->
                "http://$trimmed"
            else -> "https://$trimmed"
        }
    }
}

data class HistoryStep(
    val url: String,
    val isSearchSerp: Boolean = false,
    val searchQuery: String = "",
    val cachedHtml: String? = null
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
    var desktopMode: Boolean = false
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
        set(value) = prefs.edit().putString("search_engine", value.name).apply()

    var smartSearchFallback: Boolean
        get() = prefs.getBoolean("smart_search_fallback", true)
        set(value) = prefs.edit().putBoolean("smart_search_fallback", value).apply()

    var appTheme: String
        get() = prefs.getString("app_theme", com.nirvana.browser.ui.theme.BrowserTheme.DEFAULT_MODE) ?: com.nirvana.browser.ui.theme.BrowserTheme.DEFAULT_MODE
        set(value) = prefs.edit().putString("app_theme", value).apply()

    var forceDarkWeb: Boolean
        get() = prefs.getBoolean("force_dark_web", false)
        set(value) = prefs.edit().putBoolean("force_dark_web", value).apply()

    var textZoomPercent: Int
        get() = prefs.getInt("text_zoom_percent", 100).coerceIn(60, 160)
        set(value) = prefs.edit().putInt("text_zoom_percent", value.coerceIn(60, 160)).apply()

    var adBlockEnabled: Boolean
        get() = prefs.getBoolean("adblock_enabled", true)
        set(value) = prefs.edit().putBoolean("adblock_enabled", value).apply()

    var httpsOnly: Boolean
        get() = prefs.getBoolean("https_only", false)
        set(value) = prefs.edit().putBoolean("https_only", value).apply()

    var doNotTrack: Boolean
        get() = prefs.getBoolean("do_not_track", true)
        set(value) = prefs.edit().putBoolean("do_not_track", value).apply()

    var jsEnabled: Boolean
        get() = prefs.getBoolean("js_enabled", true)
        set(value) = prefs.edit().putBoolean("js_enabled", value).apply()

    var desktopModeDefault: Boolean
        get() = prefs.getBoolean("desktop_mode_default", false)
        set(value) = prefs.edit().putBoolean("desktop_mode_default", value).apply()

    var showShortcuts: Boolean
        get() = prefs.getBoolean("show_shortcuts", true)
        set(value) = prefs.edit().putBoolean("show_shortcuts", value).apply()

    var showBottomBar: Boolean
        get() = prefs.getBoolean("show_bottom_bar", true)
        set(value) = prefs.edit().putBoolean("show_bottom_bar", value).apply()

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
            prefs.edit().putString("custom_ad_rules", arr.toString()).apply()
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
            saveBookmarks(defaults)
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

    fun saveBookmarks(list: List<BookmarkItem>) {
        val arr = JSONArray()
        for (item in list) {
            arr.put(JSONObject().apply {
                put("title", item.title)
                put("url", item.url)
                put("createdAt", item.createdAt)
            })
        }
        prefs.edit().putString("bookmarks", arr.toString()).apply()
    }

    fun isBookmarked(url: String): Boolean {
        if (url.isEmpty()) return false
        return getBookmarks().any { it.url.equals(url, ignoreCase = true) }
    }

    fun toggleBookmark(title: String, url: String): Boolean {
        val list = getBookmarks()
        val existingIdx = list.indexOfFirst { it.url.equals(url, ignoreCase = true) }
        return if (existingIdx >= 0) {
            list.removeAt(existingIdx)
            saveBookmarks(list)
            false
        } else {
            val cleanTitle = title.ifBlank { Uri.parse(url).host ?: url }
            list.add(0, BookmarkItem(cleanTitle, url))
            saveBookmarks(list)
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
        val displayTitle = title.ifBlank { Uri.parse(url).host ?: url }
        list.add(0, HistoryItem(displayTitle, url))
        val trimmed = if (list.size > 300) list.subList(0, 300) else list
        saveHistory(trimmed)
    }

    fun saveHistory(list: List<HistoryItem>) {
        val arr = JSONArray()
        for (item in list) {
            arr.put(JSONObject().apply {
                put("title", item.title)
                put("url", item.url)
                put("visitedAt", item.visitedAt)
            })
        }
        prefs.edit().putString("history", arr.toString()).apply()
    }

    fun clearHistory() {
        prefs.edit().putString("history", "[]").apply()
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
        prefs.edit().putString("shortcuts_v2", arr.toString()).apply()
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
    fun unwrapSearchUrl(rawUrl: String): String {
        var fixed = rawUrl.trim()
        if (fixed.startsWith("//")) {
            fixed = "https:$fixed"
        }
        if (fixed.contains("duckduckgo.com/l/") && fixed.contains("uddg=")) {
            try {
                val uri = Uri.parse(fixed)
                val target = uri.getQueryParameter("uddg")
                if (!target.isNullOrBlank()) {
                    return target
                }
            } catch (_: Exception) {}
        }
        return fixed
    }

    /**
     * Detects whether a loaded search page hit a JS-challenge or anti-bot wall rather than real results.
     */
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
            SearchEngine.GOOGLE -> loadedUrl.contains("google.") && pageText.trim().length < 550
            SearchEngine.BRAVE, SearchEngine.ECOSIA -> pageText.trim().length < 220 || lower.contains("429") || lower.contains("403 forbidden")
            else -> false
        }
    }

    /** Where a results page's links came from, named on the page. */
    enum class ResultSource(val label: String) {
        DUCKDUCKGO("DuckDuckGo"),
        BING("Bing"),
        WIKIPEDIA("Wikipedia")
    }

    /**
     * Builds Nirvana's own results page for engines whose results page can't be drawn yet.
     *
     * Results come from DuckDuckGo's HTML endpoint (Bing first when Bing is the engine),
     * with Wikipedia search as the last resort. The page says which service supplied them.
     */
    fun fetchFormattedChromeSerpHtml(query: String, activeEngine: SearchEngine): String {
        var source = ResultSource.DUCKDUCKGO
        val results = if (activeEngine == SearchEngine.BING) {
            fetchBingSsrResults(query).also { source = ResultSource.BING }
                .ifEmpty { fetchDuckDuckGoSsrResults(query).also { source = ResultSource.DUCKDUCKGO } }
                .ifEmpty { fetchWikipediaFallbackResults(query).also { source = ResultSource.WIKIPEDIA } }
        } else {
            fetchDuckDuckGoSsrResults(query).also { source = ResultSource.DUCKDUCKGO }
                .ifEmpty { fetchBingSsrResults(query).also { source = ResultSource.BING } }
                .ifEmpty { fetchWikipediaFallbackResults(query).also { source = ResultSource.WIKIPEDIA } }
        }
        return buildResultsPageHtml(query, activeEngine, results, source)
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
            source.label == activeEngine.displayName -> "Results from ${source.label}"
            activeEngine == SearchEngine.GOOGLE ->
                "Results from ${source.label}. Google's results page needs JavaScript that Nirvana can't run yet."
            else -> "Results from ${source.label}. ${escapeHtml(activeEngine.displayName)} didn't return a page Nirvana could show."
        }

        val body = if (results.isEmpty()) {
            """
            <div class="empty">
              <div class="empty-t">No results for "$q"</div>
              <div class="empty-s">Check your connection and try again, or search on DuckDuckGo directly.</div>
              <a class="pill" href="https://html.duckduckgo.com/html/?q=$enc">Search on DuckDuckGo</a>
            </div>
            """.trimIndent()
        } else {
            results.joinToString("\n") { item -> resultHtml(item) }
        }

        val sourceLink = when (source) {
            ResultSource.BING -> "https://www.bing.com/search?q=$enc"
            ResultSource.WIKIPEDIA -> "https://en.m.wikipedia.org/w/index.php?search=$enc"
            ResultSource.DUCKDUCKGO -> "https://html.duckduckgo.com/html/?q=$enc"
        }

        return """
        <!DOCTYPE html>
        <html>
        <head>
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <title>$q - Search</title>
        <style>
          body { margin: 0; background: #FFFFFF; color: #1F1F1F; font-family: Roboto, Arial, sans-serif; font-size: 14px; }
          a { text-decoration: none; }
          .top { padding: 12px 16px 0 16px; border-bottom: 1px solid #EBEBEB; }
          .q { display: flex; align-items: center; height: 44px; padding: 0 16px; border-radius: 22px; background: #F1F3F4; color: #1F1F1F; font-size: 16px; }
          .tabs { display: flex; margin-top: 6px; }
          .tab { padding: 12px 12px 10px 12px; color: #5F6368; font-size: 14px; }
          .tab.on { color: #1F1F1F; border-bottom: 3px solid #1F1F1F; padding-bottom: 7px; }
          .note { color: #70757A; font-size: 12px; line-height: 17px; padding: 12px 16px 2px 16px; }
          .r { padding: 14px 16px 16px 16px; border-bottom: 1px solid #F1F3F4; }
          .site { display: flex; align-items: center; margin-bottom: 8px; }
          .fav { width: 28px; height: 28px; border-radius: 14px; background: #F1F3F4; border: 1px solid #E8EAED; display: flex; align-items: center; justify-content: center; margin-right: 12px; }
          .fav img { width: 18px; height: 18px; }
          .sn { color: #1F1F1F; font-size: 14px; line-height: 20px; }
          .crumb { color: #4D5156; font-size: 12px; line-height: 18px; }
          .t { color: #1A0DAB; font-size: 20px; line-height: 26px; }
          .s { color: #474747; font-size: 14px; line-height: 22px; margin: 6px 0 0 0; }
          .more { padding: 20px 16px 28px 16px; }
          .pill { display: block; text-align: center; padding: 12px; border-radius: 22px; background: #F1F3F4; color: #1F1F1F; font-size: 14px; }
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
              <a class="tab" href="https://www.bing.com/images/search?q=$enc">Images</a>
              <a class="tab" href="https://www.bing.com/videos/search?q=$enc">Videos</a>
              <a class="tab" href="https://www.bing.com/news/search?q=$enc">News</a>
            </div>
          </div>
          ${if (note.isNotEmpty()) "<div class=\"note\">$note</div>" else ""}
          $body
          ${if (results.isNotEmpty()) "<div class=\"more\"><a class=\"pill\" href=\"$sourceLink\">More results on ${source.label}</a></div>" else ""}
        </body>
        </html>
        """.trimIndent()
    }

    private fun resultHtml(item: SerpResultItem): String {
        val uri = try { Uri.parse(item.url) } catch (_: Exception) { null }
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
                        val u = Uri.parse(url)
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
            val uParam = Uri.parse(rawUrl).getQueryParameter("u") ?: return rawUrl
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
                        val disp = try { Uri.parse(href).host ?: href } catch (_: Exception) { href }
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
