package com.nirvana.browser.ui.pages

/** Plain-words title and advice for the error page, picked from the engine's error text. */
object ErrorPageCopy {

    fun describe(error: String): Pair<String, String> {
        val e = error.lowercase()
        return when {
            listOf("dns", "resolve", "no address", "unknown host", "name or service").any { it in e } ->
                "Can't find this site" to "Check the address for typos. If it's right, the site may be down or your connection may be offline."
            listOf("timed out", "timeout", "time out").any { it in e } ->
                "The site took too long" to "The site didn't answer in time. It may be busy; try again in a moment."
            listOf("certificate", "tls", "ssl", "handshake").any { it in e } ->
                "This connection isn't private" to "Nirvana couldn't confirm the site's security certificate, so the page wasn't opened."
            listOf("refused", "reset", "unreachable", "network", "offline", "connect").any { it in e } ->
                "You seem to be offline" to "Nirvana couldn't reach the site. Check Wi-Fi or mobile data, then try again."
            listOf("blocked").any { it in e } ->
                "This page was blocked" to "The page was stopped before it loaded."
            else ->
                "This page didn't load" to "Something went wrong while loading the page. Try again, or check the address."
        }
    }
}
