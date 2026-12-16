package com.nirvana.browser.ui.search

import android.annotation.SuppressLint
import android.graphics.Color
import android.net.Uri
import android.view.View
import android.webkit.CookieManager
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.LinearLayout
import android.widget.TextView
import com.nirvana.browser.data.BrowserPrefs
import com.nirvana.browser.data.SearchEngine
import com.nirvana.browser.data.SmartSearchService
import com.nirvana.browser.ui.theme.BrowserPalette

/**
 * Manages the in-tab Android WebView fallback container used ONLY when a search provider
 * (e.g. Google SearchGuard `/httpservice/retry/enablejs` or Ecosia Cloudflare 403) gates
 * headless HTTP requests behind an interactive JS/verification session.
 *
 * Clicking any organic search result link immediately exits Interactive Live View and opens
 * that destination website inside Nirvana's native Rust engine.
 */
class InteractiveSearchController(
    private val container: LinearLayout,
    private val bannerStrip: LinearLayout,
    private val bannerLabel: TextView,
    private val bannerAction: TextView,
    private val webView: WebView,
    private val prefs: BrowserPrefs,
    private val onProgressChanged: (Int) -> Unit,
    private val onPageStarted: (String) -> Unit,
    private val onPageFinished: (url: String, title: String) -> Unit,
    private val onOpenResultInNirvana: (String) -> Unit,
    private val onSwitchToBingFallback: () -> Unit
) {
    private var initialized = false
    private var lastLoadedUrl: String = ""

    @SuppressLint("SetJavaScriptEnabled")
    fun ensureInitialized(isIncognito: Boolean) {
        if (!initialized) {
            initialized = true
            webView.settings.apply {
                javaScriptEnabled = prefs.jsEnabled
                domStorageEnabled = !isIncognito
                useWideViewPort = true
                loadWithOverviewMode = true
                setSupportZoom(true)
                builtInZoomControls = true
                displayZoomControls = false
                allowFileAccess = false
                allowContentAccess = false
                mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            }
            CookieManager.getInstance().apply {
                setAcceptCookie(true)
                setAcceptThirdPartyCookies(webView, true)
            }
            webView.webChromeClient = object : WebChromeClient() {
                override fun onProgressChanged(view: WebView?, newProgress: Int) {
                    onProgressChanged(newProgress)
                }
            }
            webView.webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView?,
                    request: WebResourceRequest?
                ): Boolean {
                    val raw = request?.url?.toString().orEmpty()
                    return handleNavigationDecision(raw)
                }

                override fun onPageStarted(view: WebView?, url: String?, favicon: android.graphics.Bitmap?) {
                    val u = url.orEmpty()
                    if (u.isNotEmpty()) {
                        lastLoadedUrl = u
                        onPageStarted(u)
                    }
                }

                override fun onPageFinished(view: WebView?, url: String?) {
                    val u = url ?: lastLoadedUrl
                    val t = view?.title?.trim().orEmpty()
                    onPageFinished(u, t)
                }
            }
            bannerAction.setOnClickListener {
                onSwitchToBingFallback()
            }
        } else {
            webView.settings.javaScriptEnabled = prefs.jsEnabled
            webView.settings.domStorageEnabled = !isIncognito
        }
    }

    private fun handleNavigationDecision(rawUrl: String): Boolean {
        if (rawUrl.isEmpty()) return false
        val clean = SmartSearchService.unwrapSearchUrl(rawUrl)
        if (rawUrl.startsWith("intent:", true)) {
            return true
        }
        val scheme = Uri.parse(clean).scheme?.lowercase().orEmpty()
        if (scheme != "http" && scheme != "https" && scheme != "about" && scheme != "data") {
            return true
        }
        // Keep search results, pagination, Google accounts/consent, and Cloudflare challenges
        // inside the interactive WebView; hand any clicked destination site straight back to Nirvana.
        if (SmartSearchService.isSearchEngineOrChallengeHost(rawUrl)) {
            return false
        }
        onOpenResultInNirvana(clean)
        return true
    }

    fun loadInteractiveSearch(url: String, engine: SearchEngine, isIncognito: Boolean) {
        ensureInitialized(isIncognito)
        lastLoadedUrl = url
        bannerLabel.text = "Interactive Live View · ${engine.displayName} (tap any result to open in Nirvana)"
        container.visibility = View.VISIBLE
        if (webView.url != url) {
            webView.loadUrl(url)
        }
    }

    fun showExistingIfAny(url: String, engine: SearchEngine, isIncognito: Boolean) {
        ensureInitialized(isIncognito)
        bannerLabel.text = "Interactive Live View · ${engine.displayName} (tap any result to open in Nirvana)"
        container.visibility = View.VISIBLE
        if (webView.url.isNullOrEmpty() && url.isNotEmpty()) {
            lastLoadedUrl = url
            webView.loadUrl(url)
        }
    }

    fun hide() {
        container.visibility = View.GONE
    }

    fun reload() {
        if (initialized) {
            webView.reload()
        }
    }

    fun stopLoading() {
        if (initialized) {
            webView.stopLoading()
        }
    }

    fun canGoBackInWebView(): Boolean = initialized && container.visibility == View.VISIBLE && webView.canGoBack()

    fun goBackInWebView() {
        if (canGoBackInWebView()) {
            webView.goBack()
        }
    }

    fun clearIncognitoState() {
        if (initialized) {
            webView.clearCache(true)
            webView.clearHistory()
        }
    }

    @Suppress("DEPRECATION")
    fun applyTheme(palette: BrowserPalette, forceDarkWeb: Boolean) {
        bannerStrip.setBackgroundColor(palette.surfaceBg)
        bannerLabel.setTextColor(palette.secondaryText)
        bannerAction.setTextColor(palette.accentColor)
        if (!initialized) return
        val wantDark = palette.isDark || forceDarkWeb
        webView.setBackgroundColor(if (wantDark) Color.parseColor("#141413") else Color.WHITE)
        if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.TIRAMISU) {
            webView.settings.isAlgorithmicDarkeningAllowed = wantDark
        }
    }

    fun destroy() {
        if (!initialized) return
        initialized = false
        webView.stopLoading()
        webView.webChromeClient = null
        webView.destroy()
    }
}
