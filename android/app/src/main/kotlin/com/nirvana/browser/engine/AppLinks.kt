package com.nirvana.browser.engine

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri

/**
 * Links a tap hands to another app, as browsers do: `tel:` opens the dialer with the
 * number, `mailto:` the mail app, `sms:` messages, `geo:` maps, `whatsapp:` WhatsApp,
 * `upi:` a payment app, and an `intent:` link the app it names (or its web fallback).
 * Only a tap opens them; a page that sends itself to one is not followed.
 */
object AppLinks {
    /** Schemes the browser itself loads; every other scheme belongs to an app. */
    private val BROWSER_SCHEMES = setOf("http", "https", "file", "about", "data", "blob", "javascript", "view-source", "chrome")

    fun schemeOf(url: String): String {
        val colon = url.indexOf(':')
        if (colon <= 0) return ""
        val scheme = url.substring(0, colon)
        val valid = scheme[0].isLetter() && scheme.all { it.isLetterOrDigit() || it == '+' || it == '-' || it == '.' }
        return if (valid) scheme.lowercase() else ""
    }

    /** Whether a tap on [url] opens another app instead of a page. */
    fun isAppLink(url: String): Boolean {
        val scheme = schemeOf(url.trim())
        return scheme.isNotEmpty() && scheme !in BROWSER_SCHEMES
    }

    /** The web page an `intent:` link names to open when its app is not installed. */
    fun intentFallbackUrl(url: String): String? {
        val marker = ";S.browser_fallback_url="
        val start = url.indexOf(marker)
        if (start < 0) return null
        val raw = url.substring(start + marker.length).substringBefore(';')
        val decoded = try {
            java.net.URLDecoder.decode(raw, "UTF-8")
        } catch (_: IllegalArgumentException) {
            return null
        }
        return decoded.takeIf { schemeOf(it) == "http" || schemeOf(it) == "https" }
    }

    /**
     * Opens [url] in the app that handles it. Returns false when no app can (the caller
     * then says so, or loads [intentFallbackUrl]).
     */
    fun open(context: Context, url: String): Boolean {
        val intent = intentFor(url.trim()) ?: return false
        return try {
            context.startActivity(intent)
            true
        } catch (_: ActivityNotFoundException) {
            false
        } catch (_: SecurityException) {
            false
        }
    }

    private fun intentFor(url: String): Intent? {
        val intent = if (schemeOf(url) == "intent") {
            val parsed = try {
                Intent.parseUri(url, Intent.URI_INTENT_SCHEME)
            } catch (_: java.net.URISyntaxException) {
                return null
            }
            // A page may only ask for what a link can: view, in a browsable app, never a
            // named component or selector.
            if (parsed.action != null && parsed.action != Intent.ACTION_VIEW) return null
            parsed.action = Intent.ACTION_VIEW
            parsed.component = null
            parsed.selector = null
            parsed
        } else {
            Intent(Intent.ACTION_VIEW, Uri.parse(url))
        }
        intent.addCategory(Intent.CATEGORY_BROWSABLE)
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        return intent
    }
}
