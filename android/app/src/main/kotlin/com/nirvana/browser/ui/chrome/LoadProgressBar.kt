package com.nirvana.browser.ui.chrome

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.RectF
import android.util.AttributeSet
import android.view.View
import android.view.animation.DecelerateInterpolator
import android.view.animation.LinearInterpolator

/**
 * Page-load bar drawn over the top edge of the page.
 *
 * The engine does not report byte-level progress, so the bar moves quickly at first and
 * then slows down, never passing 90 % until the page has actually loaded. [finish] runs it
 * to the end and fades it out; [cancel] just fades it out.
 */
class LoadProgressBar @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null
) : View(context, attrs) {

    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val rect = RectF()
    private var fraction = 0f
    private var animator: Animator? = null

    var isRunning: Boolean = false
        private set

    fun setColor(color: Int) {
        paint.color = color
        invalidate()
    }

    fun start() {
        animator?.cancel()
        isRunning = true
        fraction = 0f
        alpha = 1f
        visibility = VISIBLE
        val quick = ValueAnimator.ofFloat(0f, 0.32f).apply {
            duration = 350
            interpolator = DecelerateInterpolator()
            addUpdateListener { setFraction(it.animatedValue as Float) }
        }
        val slow = ValueAnimator.ofFloat(0.32f, 0.9f).apply {
            duration = 9000
            interpolator = DecelerateInterpolator(2.2f)
            addUpdateListener { setFraction(it.animatedValue as Float) }
        }
        val set = android.animation.AnimatorSet().apply { playSequentially(quick, slow) }
        animator = set
        set.start()
    }

    fun finish() {
        if (!isRunning && visibility != VISIBLE) return
        isRunning = false
        animator?.cancel()
        val from = fraction
        val toEnd = ValueAnimator.ofFloat(from, 1f).apply {
            duration = 220
            interpolator = LinearInterpolator()
            addUpdateListener { setFraction(it.animatedValue as Float) }
        }
        val fade = ValueAnimator.ofFloat(1f, 0f).apply {
            duration = 260
            addUpdateListener { alpha = it.animatedValue as Float }
        }
        val set = android.animation.AnimatorSet().apply { playSequentially(toEnd, fade) }
        set.addListener(object : AnimatorListenerAdapter() {
            override fun onAnimationEnd(animation: Animator) {
                if (!isRunning) visibility = INVISIBLE
            }
        })
        animator = set
        set.start()
    }

    fun cancel() {
        if (!isRunning && visibility != VISIBLE) return
        isRunning = false
        animator?.cancel()
        val fade = ValueAnimator.ofFloat(alpha, 0f).apply {
            duration = 180
            addUpdateListener { alpha = it.animatedValue as Float }
            addListener(object : AnimatorListenerAdapter() {
                override fun onAnimationEnd(animation: Animator) {
                    if (!isRunning) visibility = INVISIBLE
                }
            })
        }
        animator = fade
        fade.start()
    }

    private fun setFraction(f: Float) {
        fraction = f
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        if (fraction <= 0f) return
        val h = height.toFloat()
        rect.set(0f, 0f, width * fraction, h)
        canvas.drawRoundRect(rect, h / 2f, h / 2f, paint)
    }
}
