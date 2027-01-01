package com.nirvana.browser.ui.theme

import android.content.Context
import android.content.res.Configuration
import androidx.appcompat.app.AppCompatDelegate
import com.nirvana.browser.R

/**
 * Colour tokens for the browser chrome in one theme.
 *
 * Raw ARGB ints rather than `Color.parseColor` so the resolver runs under plain JVM
 * unit tests without Robolectric.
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
    val backdropGlowEdge: Int,
    /** Which accent this palette uses (a key of [BrowserTheme.ACCENTS]); private tabs keep their own. */
    val accentKey: String = BrowserTheme.DEFAULT_ACCENT
) {
    /** Text drawn on top of [accentColor]. */
    val onAccent: Int get() = if (isDark && !isIncognito) 0xFF0F1420.toInt() else 0xFFFFFFFF.toInt()

    /** Soft tint behind the shield icon. */
    val shieldSoftBg: Int get() = if (isDark) 0xFF173326.toInt() else 0xFFE5F4EC.toInt()
}

/**
 * Resolves the palette for `"system"`, `"light"`, `"dark"` and `"paper"`, plus private tabs.
 *
 * Light is the default: white bars, cool-grey controls and one indigo accent (the logo's). Dark is a
 * neutral graphite rather than navy. Private tabs use a violet-tinted graphite so they
 * are never mistaken for a normal tab.
 */
object BrowserTheme {

    const val DEFAULT_MODE = "light"

    const val DEFAULT_ACCENT = "indigo"

    /**
     * Accent colours the user can pick: name, then light-theme accent, light soft tint,
     * dark-theme accent, dark soft tint, and the gradient's second stop (light, dark).
     */
    class Accent(
        val key: String,
        val label: String,
        val light: Int,
        val lightSoft: Int,
        val dark: Int,
        val darkSoft: Int,
        val endLight: Int,
        val endDark: Int
    )

    val ACCENTS: List<Accent> = listOf(
        Accent("indigo", "Indigo", 0xFF4F46E5.toInt(), 0xFFEEF0FF.toInt(), 0xFFA5B4FC.toInt(), 0xFF252A4A.toInt(), 0xFF9333EA.toInt(), 0xFFD8B4FE.toInt()),
        Accent("ocean", "Ocean", 0xFF0284C7.toInt(), 0xFFE6F3FB.toInt(), 0xFF7DD3FC.toInt(), 0xFF15303F.toInt(), 0xFF06B6D4.toInt(), 0xFF67E8F9.toInt()),
        Accent("teal", "Teal", 0xFF0D9488.toInt(), 0xFFE6F6F4.toInt(), 0xFF5EEAD4.toInt(), 0xFF17332F.toInt(), 0xFF059669.toInt(), 0xFF6EE7B7.toInt()),
        Accent("rose", "Rose", 0xFFE11D48.toInt(), 0xFFFDECEF.toInt(), 0xFFFDA4AF.toInt(), 0xFF3A1D25.toInt(), 0xFFDB2777.toInt(), 0xFFF9A8D4.toInt()),
        Accent("amber", "Amber", 0xFFD97706.toInt(), 0xFFFDF3E2.toInt(), 0xFFFCD34D.toInt(), 0xFF3A2E14.toInt(), 0xFFEA580C.toInt(), 0xFFFDBA74.toInt()),
        Accent("violet", "Violet", 0xFF7C3AED.toInt(), 0xFFF1EBFE.toInt(), 0xFFC4B5FD.toInt(), 0xFF2C2347.toInt(), 0xFFC026D3.toInt(), 0xFFF0ABFC.toInt())
    )

    fun accent(key: String): Accent = ACCENTS.find { it.key == key } ?: ACCENTS[0]

    /** [base] with [accentKey]'s colours (a private-tab palette stays as it is). */
    fun withAccent(base: BrowserPalette, accentKey: String): BrowserPalette {
        if (base.isIncognito) return base
        val a = accent(accentKey)
        // The default accent is the palette's own, so it is left exactly as designed.
        if (a.key == DEFAULT_ACCENT) return base
        return base.copy(
            accentColor = if (base.isDark) a.dark else a.light,
            accentSoftBg = if (base.isDark) a.darkSoft else a.lightSoft,
            activeRowBg = if (base.isDark) a.darkSoft else a.lightSoft,
            accentKey = a.key
        )
    }

    val SUPPORTED_MODES: List<Pair<String, String>> = listOf(
        "Light" to "light",
        "Dark" to "dark",
        "System" to "system",
        "Paper" to "paper"
    )

    fun displayLabel(mode: String): String =
        SUPPORTED_MODES.find { it.second == mode }?.first ?: "System"

    fun isSystemNight(context: Context): Boolean {
        val uiMode = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        return uiMode == Configuration.UI_MODE_NIGHT_YES
    }

    /** AppCompat night mode that makes dialogs and sheets match [appTheme]. */
    fun nightModeFor(appTheme: String): Int = when (appTheme) {
        "dark" -> AppCompatDelegate.MODE_NIGHT_YES
        "light", "paper" -> AppCompatDelegate.MODE_NIGHT_NO
        else -> AppCompatDelegate.MODE_NIGHT_FOLLOW_SYSTEM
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

        if (isIncognito) {
            return BrowserPalette(
                resolvedMode = "incognito",
                isDark = true,
                isIncognito = true,
                barBg = 0xFF17151F.toInt(),
                surfaceBg = 0xFF1F1C29.toInt(),
                omniboxBg = 0xFF2A2636.toInt(),
                controlBg = 0xFF2A2636.toInt(),
                activeRowBg = 0xFF2F2940.toInt(),
                borderColor = 0xFF332E40.toInt(),
                primaryText = 0xFFEFEDF5.toInt(),
                secondaryText = 0xFFA49FB3.toInt(),
                accentColor = 0xFFB79CF5.toInt(),
                accentSoftBg = 0xFF2E2547.toInt(),
                dangerColor = 0xFFF0807A.toInt(),
                shieldColor = 0xFF4CC38A.toInt(),
                backdropBase = 0xFF17151F.toInt(),
                backdropGlowCenter = 0xFF17151F.toInt(),
                backdropGlowEdge = 0x0017151F
            )
        }

        if (mode == "dark") {
            return BrowserPalette(
                resolvedMode = "dark",
                isDark = true,
                isIncognito = false,
                barBg = 0xFF131418.toInt(),
                surfaceBg = 0xFF1B1C21.toInt(),
                omniboxBg = 0xFF24262C.toInt(),
                controlBg = 0xFF24262C.toInt(),
                activeRowBg = 0xFF272B45.toInt(),
                borderColor = 0xFF2C2F36.toInt(),
                primaryText = 0xFFECEEF2.toInt(),
                secondaryText = 0xFF9AA1AE.toInt(),
                accentColor = 0xFFA5B4FC.toInt(),
                accentSoftBg = 0xFF252A4A.toInt(),
                dangerColor = 0xFFF0807A.toInt(),
                shieldColor = 0xFF4CC38A.toInt(),
                backdropBase = 0xFF131418.toInt(),
                backdropGlowCenter = 0xFF131418.toInt(),
                backdropGlowEdge = 0x00131418
            )
        }

        val isPaper = mode == "paper"
        return BrowserPalette(
            resolvedMode = mode,
            isDark = false,
            isIncognito = false,
            barBg = if (isPaper) 0xFFF7F8FB.toInt() else 0xFFFFFFFF.toInt(),
            surfaceBg = 0xFFFFFFFF.toInt(),
            omniboxBg = if (isPaper) 0xFFECEFF5.toInt() else 0xFFF1F4F9.toInt(),
            controlBg = if (isPaper) 0xFFECEFF5.toInt() else 0xFFF1F4F9.toInt(),
            activeRowBg = 0xFFEEF0FF.toInt(),
            borderColor = 0xFFE3E8F0.toInt(),
            primaryText = 0xFF18223A.toInt(),
            secondaryText = 0xFF5E6B82.toInt(),
            accentColor = 0xFF4F46E5.toInt(),
            accentSoftBg = 0xFFEEF0FF.toInt(),
            dangerColor = 0xFFC8413A.toInt(),
            shieldColor = 0xFF1F8A5B.toInt(),
            backdropBase = if (isPaper) 0xFFF7F8FB.toInt() else 0xFFFFFFFF.toInt(),
            backdropGlowCenter = if (isPaper) 0xFFF7F8FB.toInt() else 0xFFFFFFFF.toInt(),
            backdropGlowEdge = if (isPaper) 0x00F7F8FB else 0x00FFFFFF
        )
    }

    fun resolveForContext(context: Context, appTheme: String, isIncognito: Boolean): BrowserPalette =
        withAccent(resolvePalette(appTheme, isSystemNight(context), isIncognito), accentKeyFor(context))

    /** The accent picked in Settings (stored by BrowserPrefs.accent). */
    fun accentKeyFor(context: Context): String =
        context.getSharedPreferences("nirvana_prefs", Context.MODE_PRIVATE)
            .getString("accent", DEFAULT_ACCENT) ?: DEFAULT_ACCENT

    /** The theme overlay that gives dialogs, switches and text handles the [key] accent. */
    fun accentOverlay(key: String): Int = when (accent(key).key) {
        "ocean" -> R.style.ThemeOverlay_Nirvana_Accent_Ocean
        "teal" -> R.style.ThemeOverlay_Nirvana_Accent_Teal
        "rose" -> R.style.ThemeOverlay_Nirvana_Accent_Rose
        "amber" -> R.style.ThemeOverlay_Nirvana_Accent_Amber
        "violet" -> R.style.ThemeOverlay_Nirvana_Accent_Violet
        else -> R.style.ThemeOverlay_Nirvana_Accent_Indigo
    }

    /** Lays the picked accent over [activity]'s theme; later dialogs and sheets pick it up. */
    fun applyAccentTheme(activity: android.app.Activity) {
        activity.theme.applyStyle(accentOverlay(accentKeyFor(activity)), true)
    }
}
