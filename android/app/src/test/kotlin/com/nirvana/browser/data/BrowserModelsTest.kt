package com.nirvana.browser.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class BrowserModelsTest {

    @Test
    fun fiveDistinctSearchEnginesConfiguredCleanly() {
        val engines = SearchEngine.values()
        assertEquals(5, engines.size)
        assertEquals(
            listOf("Google", "DuckDuckGo", "Bing", "Brave", "Ecosia"),
            engines.map { it.displayName }
        )
        assertEquals(
            listOf("G", "D", "B", "Br", "E"),
            engines.map { it.shortCode }
        )
        for (engine in engines) {
            assertTrue(engine.searchUrl.startsWith("https://"))
        }
    }

    @Test
    fun searchWallDetectorIdentifiesJsAndCaptchaWalls() {
        assertTrue(
            SmartSearchService.isSearchWallOrEmpty(
                SearchEngine.GOOGLE,
                "https://www.google.com/httpservice/retry/enablejs?sei=abc",
                ""
            )
        )
        assertTrue(
            SmartSearchService.isSearchWallOrEmpty(
                SearchEngine.BRAVE,
                "https://search.brave.com/search?q=test",
                "Please verify you are a human to continue browsing."
            )
        )
        assertTrue(
            SmartSearchService.isSearchWallOrEmpty(
                SearchEngine.GOOGLE,
                "https://www.google.com/search?q=rust",
                "Google requires you to enable JavaScript to continue viewing search results cleanly on this device."
            )
        )
        assertFalse(
            SmartSearchService.isSearchWallOrEmpty(
                SearchEngine.DUCKDUCKGO,
                "https://html.duckduckgo.com/html/?q=rust",
                "Rust Programming Language https://www.rust-lang.org A language empowering everyone to build reliable and efficient software."
            )
        )
    }

    @Test
    fun aRealGoogleResultsPageIsNotTakenForAWall() {
        // The app reads at most 512 characters of page text: a results page must pass.
        val results = ("Hello - Wikipedia https://en.wikipedia.org Hello is a salutation or greeting in the " +
            "English language. Adele - Hello (Official Music Video) YouTube ").repeat(4).take(512)
        assertFalse(
            SmartSearchService.isSearchWallOrEmpty(SearchEngine.GOOGLE, "https://www.google.com/search?q=hello&sei=x", results)
        )
        assertTrue(SmartSearchService.isSearchWallOrEmpty(SearchEngine.GOOGLE, "https://www.google.com/search?q=hello", "  "))
        assertTrue(
            SmartSearchService.isSearchWallOrEmpty(
                SearchEngine.GOOGLE,
                "https://www.google.com/search?q=hello",
                "If you're having trouble accessing Google Search, please click here, or send feedback."
            )
        )
    }

    @Test
    fun googleUsesDirectGoogleUrlAndDoesNotFallBackToDuckDuckGo() {
        assertTrue(SearchEngine.GOOGLE.searchUrl.startsWith("https://www.google.com/search?q="))
        assertFalse(
            SmartSearchService.isSearchWallOrEmpty(
                SearchEngine.GOOGLE,
                "https://www.startpage.com/sp/search?query=rust",
                "Verifying your request... Calculating... Difficulty: 4"
            )
        )
        // google.com itself still counts as a wall when it sends a challenge.
        assertTrue(
            SmartSearchService.isSearchWallOrEmpty(
                SearchEngine.GOOGLE,
                "https://www.google.com/sorry/index?continue=x",
                ""
            )
        )
        // Google SERP builder must never label Google queries as "Results from DuckDuckGo".
        val googleHtml = SmartSearchService.buildResultsPageHtml(
            query = "rust",
            activeEngine = SearchEngine.GOOGLE,
            results = emptyList(),
            source = SmartSearchService.ResultSource.GOOGLE
        )
        assertTrue(googleHtml.contains("max-width: 100vw"))
        assertFalse(googleHtml.contains("Results from DuckDuckGo"))
    }

    @Test
    fun historyStepPreservesSerpAndCacheState() {
        val step = HistoryStep(
            url = "https://www.google.com/search?q=claude",
            isSearchSerp = true,
            searchQuery = "claude",
            cachedHtml = "<html><body>SERP</body></html>"
        )
        val tab = BrowserTab(id = 1L, isOnHome = false, url = "https://anthropic.com")
        tab.backStack.add(step)
        assertEquals(1, tab.backStack.size)
        assertTrue(tab.backStack.first().isSearchSerp)
        assertEquals("claude", tab.backStack.first().searchQuery)
    }

    @Test
    fun omniboxRouterDistinguishesUrlsLocalhostAndSearchQueries() {
        assertTrue(OmniboxRouter.looksLikeUrl("wikipedia.org"))
        assertTrue(OmniboxRouter.looksLikeUrl("https://docs.anthropic.com"))
        assertTrue(OmniboxRouter.looksLikeUrl("localhost:8080/test"))
        assertEquals("https://wikipedia.org", OmniboxRouter.normalizeUrl("wikipedia.org"))
        assertEquals("http://localhost:8080/test", OmniboxRouter.normalizeUrl("localhost:8080/test"))

        assertFalse(OmniboxRouter.looksLikeUrl("rust programming"))
        assertFalse(OmniboxRouter.looksLikeUrl("claude"))
        assertFalse(OmniboxRouter.looksLikeUrl(".hidden"))
        assertFalse(OmniboxRouter.looksLikeUrl(""))
    }

    @Test
    fun bingNonRedirectUrlPassesThroughUnchanged() {
        assertEquals(
            "https://www.rust-lang.org/",
            SmartSearchService.unwrapBingRedirectUrl("https://www.rust-lang.org/")
        )
    }

    @Test
    fun googleCustomSearchJsonParserAndLiveHandoffRoutingWorkCleanly() {
        val sampleJson = """
            {
              "items": [
                {
                  "title": "<b>Rust</b> Programming Language",
                  "link": "https://www.rust-lang.org/",
                  "displayLink": "www.rust-lang.org",
                  "snippet": "Empowering everyone to build reliable and efficient software."
                },
                {
                  "title": "Unsafe link",
                  "link": "javascript:alert(1)",
                  "snippet": "ignored"
                }
              ]
            }
        """.trimIndent()
        val parsed = SmartSearchService.parseGoogleCustomSearchJson(sampleJson)
        assertEquals(1, parsed.size)
        assertEquals("https://www.rust-lang.org/", parsed[0].url)
        assertEquals("Rust Programming Language", parsed[0].title)

        assertTrue(SmartSearchService.isUnavailableSerpHtml("<section data-nirvana-unavailable=\"1\">"))
        assertFalse(SmartSearchService.isUnavailableSerpHtml("<article class=\"result-card\">ok</article>"))
    }

    @Test
    fun omniboxSearchesNumbersAbbreviationsAndOtherSchemes() {
        // Numbers and abbreviations are searches, not https://3.14 or https://e.g.
        assertFalse(OmniboxRouter.looksLikeUrl("3.14"))
        assertFalse(OmniboxRouter.looksLikeUrl("e.g."))
        assertFalse(OmniboxRouter.looksLikeUrl("a..b"))
        assertFalse(OmniboxRouter.looksLikeUrl("v1.2"))
        assertFalse(OmniboxRouter.looksLikeUrl("tab\tname.org"))
        // Another scheme would become a broken https:// address, so it is searched.
        assertFalse(OmniboxRouter.looksLikeUrl("mailto:someone@example.com"))
        assertFalse(OmniboxRouter.looksLikeUrl("ftp://ftp.example.org/file"))
        assertFalse(OmniboxRouter.looksLikeUrl("javascript:alert(document.domain)"))
    }

    @Test
    fun omniboxStillLoadsAddressesHostsAndIps() {
        for (url in listOf(
            "example.com", "www.example.co.uk/path?q=1#top", "example.com:8080/x", "example.com.",
            "sub-domain.my_site.org", "user@example.com/inbox", "192.168.1.1", "192.168.1.1:8080/admin",
            "[::1]:8080", "xn--80ak6aa92e.com", "bücher.de", "localhost", "localhost:3000",
            "HTTPS://Example.COM", "file:///sdcard/a.html", "data:text/html,hi"
        )) {
            assertTrue(url, OmniboxRouter.looksLikeUrl(url))
        }
        assertFalse(OmniboxRouter.looksLikeUrl("999.1.1.1"))
        assertEquals("https://example.com:8080/x", OmniboxRouter.normalizeUrl("example.com:8080/x"))
        assertEquals("https://192.168.1.1", OmniboxRouter.normalizeUrl("192.168.1.1"))
    }

    @Test
    fun duckDuckGoClickThroughLinksUnwrapOnlyToWebPages() {
        assertEquals(
            "https://www.rust-lang.org/learn?a=1&b=2",
            SmartSearchService.unwrapSearchUrl(
                "https://duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2Flearn%3Fa%3D1%26b%3D2&rut=abc"
            )
        )
        assertEquals(
            "https://example.org/",
            SmartSearchService.unwrapSearchUrl("//html.duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2F")
        )
        // A javascript: or file: target is never followed out of the redirect.
        for (bad in listOf("javascript%3Aalert(1)", "file%3A%2F%2F%2Fsdcard%2Fx", "data%3Atext%2Fhtml%2Chi")) {
            val link = "https://duckduckgo.com/l/?uddg=$bad"
            assertEquals(link, SmartSearchService.unwrapSearchUrl(link))
        }
        // Another site that only mentions DuckDuckGo's path is not a DuckDuckGo link.
        val other = "https://evil.example/duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.org%2F"
        assertEquals(other, SmartSearchService.unwrapSearchUrl(other))
        val lookalike = "https://duckduckgo.com.evil.example/l/?uddg=https%3A%2F%2Fexample.org%2F"
        assertEquals(lookalike, SmartSearchService.unwrapSearchUrl(lookalike))
    }

    @Test
    fun pagesMayOpenWebPagesButNotLocalFilesOrScriptAddresses() {
        val web = "https://example.org/page"
        assertTrue(NavigationPolicy.pageMayNavigate(web, "https://other.example/"))
        assertTrue(NavigationPolicy.pageMayNavigate(web, "HTTP://plain.example/"))
        for (target in listOf(
            "file:///data/data/com.nirvana.browser/shared_prefs/x.xml",
            "FILE:///sdcard/Download/a.html",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "content://com.android.providers/x",
            "intent://scan/#Intent;scheme=zxing;end",
            "",
            "relative/path"
        )) {
            assertFalse(target, NavigationPolicy.pageMayNavigate(web, target))
        }
        // A local page the user opened may link to other local files.
        assertTrue(NavigationPolicy.pageMayNavigate("file:///sdcard/Download/a.html", "file:///sdcard/Download/b.html"))
        assertTrue(NavigationPolicy.pageMayNavigate("file:///sdcard/a.html", "https://example.org/"))
    }
}
