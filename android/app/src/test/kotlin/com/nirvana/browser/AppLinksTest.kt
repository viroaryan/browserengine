package com.nirvana.browser

import com.nirvana.browser.engine.AppLinks
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AppLinksTest {
    @Test
    fun appSchemesAreRecognised() {
        for (url in listOf("tel:+91 98765 43210", "mailto:a@b.com", "sms:123", "geo:0,0?q=Delhi", "whatsapp://send?text=hi", "upi://pay?pa=x", "intent://scan/#Intent;scheme=zxing;end", "TEL:100")) {
            assertTrue(url, AppLinks.isAppLink(url))
        }
        for (url in listOf("https://example.com", "http://a", "file:///sdcard/a.html", "about:blank", "javascript:void(0)", "data:text/html,hi", "/relative", "page.html", "")) {
            assertFalse(url, AppLinks.isAppLink(url))
        }
    }

    @Test
    fun schemeOfRejectsNonSchemes() {
        assertEquals("tel", AppLinks.schemeOf("Tel:1"))
        assertEquals("", AppLinks.schemeOf("1tel:2"))
        assertEquals("", AppLinks.schemeOf("a b:c"))
    }

    @Test
    fun intentFallbackIsAWebPageOnly() {
        assertEquals(
            "https://example.com/app?x=1",
            AppLinks.intentFallbackUrl("intent://x#Intent;scheme=foo;S.browser_fallback_url=https%3A%2F%2Fexample.com%2Fapp%3Fx%3D1;end"),
        )
        assertNull(AppLinks.intentFallbackUrl("intent://x#Intent;S.browser_fallback_url=javascript%3Aalert(1);end"))
        assertNull(AppLinks.intentFallbackUrl("intent://x#Intent;scheme=foo;end"))
    }
}
