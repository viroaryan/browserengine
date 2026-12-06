package com.nirvana.browser.ui

import com.nirvana.browser.R
import com.nirvana.browser.ui.home.HomeController
import com.nirvana.browser.ui.theme.BrowserTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class BrowserThemeTest {

    @Test
    fun systemThemeFollowsOsNightMode() {
        val day = BrowserTheme.resolvePalette("system", isSystemNight = false, isIncognito = false)
        assertEquals("light", day.resolvedMode)
        assertFalse(day.isDark)
        assertEquals(0xFFFFFFFF.toInt(), day.barBg)
        assertEquals(0xFF2563EB.toInt(), day.accentColor)

        val night = BrowserTheme.resolvePalette("system", isSystemNight = true, isIncognito = false)
        assertEquals("dark", night.resolvedMode)
        assertTrue(night.isDark)
        assertEquals(0xFF0B0F17.toInt(), night.barBg)
        assertEquals(0xFF3B82F6.toInt(), night.accentColor)
    }

    @Test
    fun explicitThemesAndIncognitoResolveDistinctPalettes() {
        val paper = BrowserTheme.resolvePalette("paper", isSystemNight = true, isIncognito = false)
        assertEquals("paper", paper.resolvedMode)
        assertFalse(paper.isDark)
        assertEquals(0xFFF8FAFC.toInt(), paper.barBg)

        val dark = BrowserTheme.resolvePalette("dark", isSystemNight = false, isIncognito = false)
        assertEquals("dark", dark.resolvedMode)
        assertTrue(dark.isDark)

        val incog = BrowserTheme.resolvePalette("light", isSystemNight = false, isIncognito = true)
        assertEquals("incognito", incog.resolvedMode)
        assertTrue(incog.isDark)
        assertTrue(incog.isIncognito)
        assertEquals(0xFFA855F7.toInt(), incog.accentColor)
        assertNotEquals(dark.barBg, incog.barBg)

        // Ensure stale warm/peach prototype colors are gone from active row highlights
        assertNotEquals(0xFFFBF1EC.toInt(), paper.activeRowBg)
        assertNotEquals(0xFF2E2623.toInt(), dark.activeRowBg)
    }

    @Test
    fun displayLabelsAndShortcutMappingStayValid() {
        assertEquals("Follow System", BrowserTheme.displayLabel("system"))
        assertEquals("Midnight Dark", BrowserTheme.displayLabel("dark"))
        assertEquals("Follow System", BrowserTheme.displayLabel("unknown"))

        assertEquals(R.drawable.ic_site_google, HomeController.shortcutDrawableRes("google"))
        assertEquals(R.drawable.ic_site_github, HomeController.shortcutDrawableRes("github"))
        assertEquals(R.drawable.ic_globe, HomeController.shortcutDrawableRes("custom"))
    }
}
