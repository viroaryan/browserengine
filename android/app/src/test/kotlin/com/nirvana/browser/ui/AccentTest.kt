package com.nirvana.browser.ui

import com.nirvana.browser.ui.theme.BrowserTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Test

class AccentTest {

    @Test
    fun defaultAccentKeepsThePaletteAsDesigned() {
        val light = BrowserTheme.resolvePalette("light", isSystemNight = false)
        assertSame(light, BrowserTheme.withAccent(light, BrowserTheme.DEFAULT_ACCENT))
        assertEquals(BrowserTheme.DEFAULT_ACCENT, light.accentKey)
    }

    @Test
    fun pickedAccentRecoloursLightAndDark() {
        val ocean = BrowserTheme.accent("ocean")
        val light = BrowserTheme.withAccent(BrowserTheme.resolvePalette("light", false), "ocean")
        assertEquals(ocean.light, light.accentColor)
        assertEquals(ocean.lightSoft, light.accentSoftBg)
        assertEquals("ocean", light.accentKey)

        val dark = BrowserTheme.withAccent(BrowserTheme.resolvePalette("dark", false), "ocean")
        assertEquals(ocean.dark, dark.accentColor)
        assertEquals(ocean.darkSoft, dark.activeRowBg)
    }

    @Test
    fun privateTabsAndUnknownKeysAreSafe() {
        val incog = BrowserTheme.resolvePalette("light", false, isIncognito = true)
        assertSame(incog, BrowserTheme.withAccent(incog, "rose"))
        assertEquals("indigo", BrowserTheme.accent("no-such-colour").key)
        assertEquals(6, BrowserTheme.ACCENTS.map { it.key }.toSet().size)
    }

    @Test
    fun everyAccentHasItsOwnThemeOverlay() {
        val overlays = BrowserTheme.ACCENTS.map { BrowserTheme.accentOverlay(it.key) }
        assertEquals(BrowserTheme.ACCENTS.size, overlays.toSet().size)
        assertEquals(BrowserTheme.accentOverlay("indigo"), BrowserTheme.accentOverlay("unknown"))
    }
}
