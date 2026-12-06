package com.nirvana.browser.ui

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RadialGradient
import android.graphics.Shader
import android.util.AttributeSet
import android.view.View
import com.nirvana.browser.ui.theme.BrowserTheme

/**
 * Clean flagship browser start-page backdrop delegating palette tokens to [BrowserTheme].
 * Supports Follow System, Pure Light, Soft Slate, Midnight Dark, and Incognito palettes.
 */
class AuroraBackdropView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null,
    defStyleAttr: Int = 0
) : View(context, attrs, defStyleAttr) {

    var themeMode: String = "system"
        set(value) {
            if (field != value) {
                field = value
                invalidate()
            }
        }

    var isIncognito: Boolean = false
        set(value) {
            if (field != value) {
                field = value
                invalidate()
            }
        }

    private val bgPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val glowPaint = Paint(Paint.ANTI_ALIAS_FLAG)

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        val w = width.toFloat().coerceAtLeast(1f)
        val h = height.toFloat().coerceAtLeast(1f)
        val palette = BrowserTheme.resolveForContext(context, themeMode, isIncognito)

        bgPaint.color = palette.backdropBase
        canvas.drawRect(0f, 0f, w, h, bgPaint)

        // Subtle, barely perceptible ambient radial depth behind the brand header
        val radius = (w * 0.85f).coerceAtLeast(1f)
        glowPaint.shader = RadialGradient(
            w * 0.5f,
            h * 0.14f,
            radius,
            palette.backdropGlowCenter,
            palette.backdropGlowEdge,
            Shader.TileMode.CLAMP
        )
        canvas.drawRect(0f, 0f, w, h * 0.65f, glowPaint)
    }
}
