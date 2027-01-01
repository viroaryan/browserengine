package com.nirvana.browser.ui

import com.nirvana.browser.R
import com.nirvana.browser.ui.home.HomeController
import org.junit.Assert.assertEquals
import org.junit.Test

class HomeGreetingTest {
    @Test
    fun greetingFollowsTheClock() {
        assertEquals(R.string.greeting_night, HomeController.greetingRes(3))
        assertEquals(R.string.greeting_morning, HomeController.greetingRes(5))
        assertEquals(R.string.greeting_morning, HomeController.greetingRes(11))
        assertEquals(R.string.greeting_afternoon, HomeController.greetingRes(12))
        assertEquals(R.string.greeting_evening, HomeController.greetingRes(17))
        assertEquals(R.string.greeting_evening, HomeController.greetingRes(22))
        assertEquals(R.string.greeting_night, HomeController.greetingRes(23))
    }
}

class RecentPagesTest {
    @Test
    fun recentPagesSkipSearchResultsAndRepeats() {
        val h = listOf(
            com.nirvana.browser.data.HistoryItem("Q", "https://www.google.com/search?q=taj", 5),
            com.nirvana.browser.data.HistoryItem("Taj Mahal", "https://en.wikipedia.org/wiki/Taj_Mahal", 4),
            com.nirvana.browser.data.HistoryItem("Taj Mahal", "https://en.wikipedia.org/wiki/Taj_Mahal#History", 3),
            com.nirvana.browser.data.HistoryItem("GitHub", "https://github.com/", 2)
        )
        val r = HomeController.recentPages(h)
        assertEquals(listOf("https://en.wikipedia.org/wiki/Taj_Mahal", "https://github.com/"), r.map { it.url })
    }
}

class HistorySearchTest {
    @Test
    fun everyWordMustMatchTitleOrAddress() {
        val item = com.nirvana.browser.data.HistoryItem("Taj Mahal - Wikipedia", "https://en.wikipedia.org/wiki/Taj_Mahal", 1)
        val s = com.nirvana.browser.ui.sheets.BrowserListsSheet
        org.junit.Assert.assertTrue(s.matchesHistory(item, ""))
        org.junit.Assert.assertTrue(s.matchesHistory(item, "taj wikipedia"))
        org.junit.Assert.assertTrue(s.matchesHistory(item, "  MAHAL  "))
        org.junit.Assert.assertFalse(s.matchesHistory(item, "taj github"))
    }
}
