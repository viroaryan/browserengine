package com.nirvana.browser.data

import org.junit.Assert.assertEquals
import org.junit.Test

class SearchTextTest {

    @Test
    fun decodesNumericAndNamedEntities() {
        assertEquals("The world's #1 — free", SmartSearchService.decodeHtmlBasic("The world&#x27;s #1 &mdash; free"))
        assertEquals("A & B", SmartSearchService.decodeHtmlBasic("A &#38; B"))
        assertEquals("literal &lt;", SmartSearchService.decodeHtmlBasic("literal &amp;lt;"))
    }

    @Test
    fun inlineTagsDoNotAddSpacesButBlockTagsDo() {
        assertEquals("ad-free, ads.", SmartSearchService.cleanTagText("<b>ad</b>-free, <strong>ads</strong>."))
        assertEquals("one two", SmartSearchService.cleanTagText("one<br>two"))
        assertEquals("a b", SmartSearchService.cleanTagText("<span class=\"x\">a</span> <em>b</em>"))
    }
}
