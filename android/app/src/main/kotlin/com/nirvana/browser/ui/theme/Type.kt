package com.nirvana.browser.ui.theme

import android.content.Context
import android.graphics.Typeface
import android.util.TypedValue
import android.widget.TextView
import androidx.core.content.res.ResourcesCompat
import com.nirvana.browser.R

/**
 * Type scale for the browser chrome. One family (Geist) in four weights.
 *
 * Sizes follow a 1.125 step from a 14sp body, so every screen uses the same handful
 * of sizes instead of one-off values.
 */
enum class TextRole(val sizeSp: Float, val weight: Int, val letterSpacing: Float) {
    /** Start page wordmark. */
    DISPLAY(30f, 600, -0.025f),
    /** Screen titles such as "Settings". */
    TITLE(22f, 600, -0.015f),
    /** Sheet and dialog titles. */
    HEADLINE(17f, 600, -0.01f),
    /** Row titles, menu items, primary labels. */
    BODY(15f, 400, 0f),
    /** Emphasised row titles. */
    BODY_STRONG(15f, 500, 0f),
    /** Secondary lines under a row title. */
    SUPPORTING(13f, 400, 0f),
    /** Section labels above a group of rows. */
    LABEL(13f, 500, 0.005f),
    /** Shortcut names, small captions, button captions. */
    CAPTION(12f, 400, 0.005f),
    /** Small counters inside badges. */
    MICRO(10f, 600, 0.01f)
}

object Type {
    private val cache = HashMap<Int, Typeface>()

    /** Geist at [weight] (400, 500, 600 or 700), falling back to the system sans-serif. */
    fun face(context: Context, weight: Int): Typeface {
        cache[weight]?.let { return it }
        val res = when {
            weight >= 700 -> R.font.geist_bold
            weight >= 600 -> R.font.geist_semibold
            weight >= 500 -> R.font.geist_medium
            else -> R.font.geist_regular
        }
        val tf = try {
            ResourcesCompat.getFont(context, res)
        } catch (_: Exception) {
            null
        } ?: Typeface.create("sans-serif", if (weight >= 600) Typeface.BOLD else Typeface.NORMAL)
        cache[weight] = tf
        return tf
    }

    fun apply(view: TextView, role: TextRole) {
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, role.sizeSp)
        view.typeface = face(view.context, role.weight)
        view.letterSpacing = role.letterSpacing
        view.includeFontPadding = false
    }

    fun weight(view: TextView, weight: Int) {
        view.typeface = face(view.context, weight)
    }
}
