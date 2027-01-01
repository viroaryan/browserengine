package com.nirvana.browser.ui

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.LinearGradient
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.RadialGradient
import android.graphics.Shader
import android.os.Build
import android.util.AttributeSet
import android.view.View
import android.view.animation.LinearInterpolator
import androidx.core.graphics.ColorUtils
import com.nirvana.browser.ui.theme.BrowserPalette
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.sin

/**
 * The start page's backdrop: three large, soft colour glows (indigo, violet, cyan) that
 * drift slowly behind the logo and search box, over the palette's base colour.
 *
 * Each glow is one radial gradient built once per palette and moved with its shader
 * matrix, so a frame is four rect fills. The drift pauses while the view is hidden and
 * never starts when the system's animations are off; the glows then rest in place.
 */
class AuroraBackdropView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null,
    defStyleAttr: Int = 0
) : View(context, attrs, defStyleAttr) {

    private class Glow(
        val cx: Float,
        val cy: Float,
        val radius: Float,
        val driftX: Float,
        val driftY: Float,
        val phase: Float,
        val speed: Float
    ) {
        val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        val matrix = Matrix()
    }

    // Positions and sizes are fractions of the view's width (y of the first screen); the
    // glows sit behind the logo, the search box and the shortcuts.
    private val glows = listOf(
        Glow(cx = 0.12f, cy = 0.20f, radius = 0.80f, driftX = 0.10f, driftY = 0.05f, phase = 0f, speed = 1f),
        Glow(cx = 0.92f, cy = 0.14f, radius = 0.72f, driftX = 0.08f, driftY = 0.06f, phase = 2.1f, speed = 0.8f),
        Glow(cx = 0.55f, cy = 0.55f, radius = 0.70f, driftX = 0.14f, driftY = 0.05f, phase = 4.2f, speed = 1.25f)
    )

    private val basePaint = Paint()
    // Fades the glows out under the toolbar, so the page meets the bar without an edge.
    private val topFadePaint = Paint()
    private var topFadeKey = 0L
    private var palette: BrowserPalette? = null
    private var t = 0f

    private val animator = ValueAnimator.ofFloat(0f, (2 * PI).toFloat()).apply {
        duration = 26_000L
        repeatCount = ValueAnimator.INFINITE
        interpolator = LinearInterpolator()
        addUpdateListener {
            t = it.animatedValue as Float
            invalidate()
        }
    }

    fun setPalette(p: BrowserPalette) {
        if (palette == p) return
        palette = p
        basePaint.color = p.backdropBase
        val colors = glowColors(p)
        for ((i, g) in glows.withIndex()) {
            val c = colors[i]
            val a = Color.alpha(c)
            g.paint.shader = RadialGradient(
                0f, 0f, 1f,
                intArrayOf(
                    c,
                    ColorUtils.setAlphaComponent(c, a * 2 / 5),
                    ColorUtils.setAlphaComponent(c, 0)
                ),
                floatArrayOf(0f, 0.5f, 1f),
                Shader.TileMode.CLAMP
            )
        }
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        if (palette == null) return
        val w = width.toFloat()
        val h = height.toFloat()
        if (w <= 0f || h <= 0f) return
        canvas.drawRect(0f, 0f, w, h, basePaint)
        val screenH = minOf(h, w * 2.2f)
        for (g in glows) {
            val a = t * g.speed + g.phase
            val x = (g.cx + g.driftX * sin(a)) * w
            val y = (g.cy + g.driftY * cos(a * 0.9f)) * screenH
            val r = g.radius * w * (1f + 0.06f * sin(a * 1.3f))
            g.matrix.setScale(r, r)
            g.matrix.postTranslate(x, y)
            g.paint.shader?.setLocalMatrix(g.matrix)
            canvas.drawRect(0f, 0f, w, h, g.paint)
        }
        val fadeH = 72f * resources.displayMetrics.density
        val key = (basePaint.color.toLong() shl 32) or fadeH.toLong()
        if (key != topFadeKey || topFadePaint.shader == null) {
            topFadeKey = key
            topFadePaint.shader = LinearGradient(
                0f, 0f, 0f, fadeH,
                basePaint.color, ColorUtils.setAlphaComponent(basePaint.color, 0),
                Shader.TileMode.CLAMP
            )
        }
        canvas.drawRect(0f, 0f, w, fadeH, topFadePaint)
    }

    override fun onVisibilityAggregated(isVisible: Boolean) {
        super.onVisibilityAggregated(isVisible)
        if (isVisible && animationsEnabled()) {
            if (!animator.isStarted) animator.start() else animator.resume()
        } else if (animator.isStarted) {
            animator.pause()
        }
    }

    override fun onDetachedFromWindow() {
        animator.cancel()
        super.onDetachedFromWindow()
    }

    private fun animationsEnabled(): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            ValueAnimator.areAnimatorsEnabled()
        } else {
            android.provider.Settings.Global.getFloat(
                context.contentResolver,
                android.provider.Settings.Global.ANIMATOR_DURATION_SCALE,
                1f
            ) > 0f
        }

    companion object {
        /** The three glow colours (with alpha) for a palette. */
        fun glowColors(p: BrowserPalette): IntArray {
            if (p.isIncognito) return intArrayOf(0x707C3AED, 0x58A855F7, 0x383B82F6)
            // The first two glows follow the chosen accent; the third stays a cool cyan.
            val a = com.nirvana.browser.ui.theme.BrowserTheme.accent(p.accentKey)
            val (main, end) = a.light to a.endLight
            val (m, e, c) = when {
                p.isDark -> Triple(0x70, 0x50, 0x3806B6D4)
                p.resolvedMode == "paper" -> Triple(0x2A, 0x22, 0x1E22D3EE)
                else -> Triple(0x48, 0x3C, 0x3822D3EE)
            }
            return intArrayOf(ColorUtils.setAlphaComponent(main, m), ColorUtils.setAlphaComponent(end, e), c)
        }
    }
}
