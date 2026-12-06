package com.nirvana.browser.ui.chrome

import android.content.Context
import android.graphics.drawable.GradientDrawable

/**
 * Stateless shape & pill drawable builders shared across the browser chrome,
 * tab switcher cards, start page shortcuts, and modal sheets.
 */
object DrawableFactory {

    fun dp(context: Context, value: Int): Int =
        (value * context.resources.displayMetrics.density).toInt()

    fun strokeBox(
        context: Context,
        fillColor: Int,
        strokeColor: Int,
        cornerDp: Float,
        strokeDp: Float = 1f
    ): GradientDrawable {
        val density = context.resources.displayMetrics.density
        return GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = cornerDp * density
            setColor(fillColor)
            setStroke((strokeDp * density).toInt().coerceAtLeast(1), strokeColor)
        }
    }

    fun filledBox(
        context: Context,
        fillColor: Int,
        cornerDp: Float
    ): GradientDrawable {
        val density = context.resources.displayMetrics.density
        return GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = cornerDp * density
            setColor(fillColor)
        }
    }

    fun topRoundedBox(
        context: Context,
        fillColor: Int,
        topCornerDp: Float
    ): GradientDrawable {
        val r = topCornerDp * context.resources.displayMetrics.density
        return GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadii = floatArrayOf(r, r, r, r, 0f, 0f, 0f, 0f)
            setColor(fillColor)
        }
    }

    fun circleBadge(fillColor: Int): GradientDrawable = GradientDrawable().apply {
        shape = GradientDrawable.OVAL
        setColor(fillColor)
    }
}
