package com.nirvana.browser.ui

import com.nirvana.browser.ui.pages.ReaderStyle
import com.nirvana.browser.ui.theme.BrowserTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ReaderStyleTest {
    private val page = "<html><head><style>body{}</style></head><body>" +
        "<div class=\"reader-badge\">NIRVANA READER VIEW</div><h1>T</h1><p>" +
        List(460) { "word" }.joinToString(" ") + "</p></body></html>"

    @Test
    fun readingTimeCountsWordsNotMarkup() {
        assertEquals(3, ReaderStyle.readingMinutes(page))
        assertEquals(1, ReaderStyle.readingMinutes("<p>hi</p>"))
    }

    @Test
    fun applyAddsTheStyleAndBadge() {
        val out = ReaderStyle.apply(page, BrowserTheme.resolvePalette("dark", true), "example.com")
        assertTrue(out.contains("Reader view · example.com · 3 min read"))
        assertTrue(out.contains("#16171B"))
        assertTrue(out.indexOf("#16171B") < out.indexOf("</head>"))
    }
}
