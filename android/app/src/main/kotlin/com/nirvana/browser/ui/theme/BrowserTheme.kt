package com.nirvana.browser.ui.theme

import android.content.Context
import android.content.res.Configuration

/**
 * Immutable UI color tokens across Pure Light, Soft Slate, Midnight Dark, and Incognito modes.
 *
 * Uses raw ARGB ints rather than `android.graphics.Color.parseColor` so resolution logic
 * executes natively under standard JVM unit tests without Robolectric mocks.
 */
data class BrowserPalette(
    val resolvedMode: String,
    val isDark: Boolean,
    val isIncognito: Boolean,
    val barBg: Int,
    val surfaceBg: Int,
    val omniboxBg: Int,
    val controlBg: Int,
    val activeRowBg: Int,
    val borderColor: Int,
    val primaryText: Int,
    val secondaryText: Int,
    val accentColor: Int,
    val accentSoftBg: Int,
    val dangerColor: Int,
    val shieldColor: Int,
    val backdropBase: Int,
    val backdropGlowCenter: Int,
    val backdropGlowEdge: Int
)

/**
 * Central theme resolver supporting `"system"` (default OS dark/light detection),
 * `"light"`, `"dark"`, and `"paper"` (Soft Slate), plus Incognito private overrides.
 */
object BrowserTheme {

    val SUPPORTED_MODES: List<Pair<String, String>> = listOf(
        "Follow System" to "system",
        "Pure Light" to "light",
        "Midnight Dark" to "dark",
        "Soft Slate" to "paper"
    )

    fun displayLabel(mode: String): String =
        SUPPORTED_MODES.find { it.second == mode }?.first ?: "Follow System"

    fun isSystemNight(context: Context): Boolean {
        val uiMode = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        return uiMode == Configuration.UI_MODE_NIGHT_YES
    }

    fun resolveEffectiveMode(appTheme: String, isSystemNight: Boolean): String = when (appTheme) {
        "light" -> "light"
        "dark" -> "dark"
        "paper" -> "paper"
        else -> if (isSystemNight) "dark" else "light"
    }

    fun resolvePalette(
        appTheme: String,
        isSystemNight: Boolean,
        isIncognito: Boolean = false
    ): BrowserPalette {
        val mode = resolveEffectiveMode(appTheme, isSystemNight)
        val isDark = isIncognito || mode == "dark"

        if (isIncognito) {
            return BrowserPalette(
                resolvedMode = "incognito",
                isDark = true,
                isIncognito = true,
                barBg = 0xFF111118.toInt(),
                surfaceBg = 0xFF181822.toInt(),
                omniboxBg = 0xFF1F1E2C.toInt(),
                controlBg = 0xFF282738.toInt(),
                activeRowBg = 0xFF2B2840.toInt(),
                borderColor = 0xFF2F2D42.toInt(),
                primaryText = 0xFFF8FAFC.toInt(),
                secondaryText = 0xFF94A3B8.toInt(),
                accentColor = 0xFFA855F7.toInt(),
                accentSoftBg = 0xFF2E1065.toInt(),
                dangerColor = 0xFFF87171.toInt(),
                shieldColor = 0xFF34D399.toInt(),
                backdropBase = 0xFF111118.toInt(),
                backdropGlowCenter = 0xFF241F3A.toInt(),
                backdropGlowEdge = 0x00111118
            )
        }

        if (isDark) {
            return BrowserPalette(
                resolvedMode = "dark",
                isDark = true,
                isIncognito = false,
                barBg = 0xFF0B0F17.toInt(),
                surfaceBg = 0xFF131926.toInt(),
                omniboxBg = 0xFF1E293B.toInt(),
                controlBg = 0xFF1E293B.toInt(),
                activeRowBg = 0xFF1E293B.toInt(),
                borderColor = 0xFF334155.toInt(),
                primaryText = 0xFFF8FAFC.toInt(),
                secondaryText = 0xFF94A3B8.toInt(),
                accentColor = 0xFF3B82F6.toInt(),
                accentSoftBg = 0xFF172554.toInt(),
                dangerColor = 0xFFF87171.toInt(),
                shieldColor = 0xFF34D399.toInt(),
                backdropBase = 0xFF0B0F17.toInt(),
                backdropGlowCenter = 0xFF172554.toInt(),
                backdropGlowEdge = 0x000B0F17
            )
        }

        val isPaper = mode == "paper"
        return BrowserPalette(
            resolvedMode = mode,
            isDark = false,
            isIncognito = false,
            barBg = if (isPaper) 0xFFF8FAFC.toInt() else 0xFFFFFFFF.toInt(),
            surfaceBg = 0xFFFFFFFF.toInt(),
            omniboxBg = if (isPaper) 0xFFEFF6FF.toInt() else 0xFFF1F5F9.toInt(),
            controlBg = 0xFFF1F5F9.toInt(),
            activeRowBg = 0xFFEFF6FF.toInt(),
            borderColor = 0xFFE2E8F0.toInt(),
            primaryText = 0xFF0F172A.toInt(),
            secondaryText = 0xFF64748B.toInt(),
            accentColor = 0xFF2563EB.toInt(),
            accentSoftBg = 0xFFDBEAFE.toInt(),
            dangerColor = 0xFFDC2626.toInt(),
            shieldColor = 0xFF059669.toInt(),
            backdropBase = if (isPaper) 0xFFF8FAFC.toInt() else 0xFFFFFFFF.toInt(),
            backdropGlowCenter = if (isPaper) 0xFFEFF6FF.toInt() else 0xFFF1F5F9.toInt(),
            backdropGlowEdge = if (isPaper) 0x00F8FAFC else 0x00FFFFFF
        )
    }

    fun resolveForContext(context: Context, appTheme: String, isIncognito: Boolean): BrowserPalette =
        resolvePalette(appTheme, isSystemNight(context), isIncognito)
}
