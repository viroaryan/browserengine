package com.nirvana.browser.ui.chrome

import android.content.Context
import android.view.View
import android.view.animation.DecelerateInterpolator

/**
 * Chrome-style GPU-translated bottom bar controller.
 *
 * Uses pure hardware `translationY` on an overlaid bottom bar so hiding/showing controls
 * NEVER triggers a `SurfaceView` layout pass, `surfaceChanged()`, or engine resize stall.
 */
class ToolbarScrollBehavior(
    context: Context,
    private val bottomBar: View
) {
    private val density = context.resources.displayMetrics.density
    private val hideThresholdPx = 56f * density
    private val showThresholdPx = -20f * density
    private val toggleCooldownMs = 180L
    private val animDurationMs = 160L
    private val interpolator = DecelerateInterpolator()

    private var accumulatedDy = 0f
    private var lastToggleTime = 0L
    private var isCollapsed = false

    var allowBottomBar: Boolean = true
        set(value) {
            field = value
            bottomBar.animate().cancel()
            if (!value) {
                isCollapsed = false
                bottomBar.visibility = View.GONE
                bottomBar.translationY = 0f
            } else {
                bottomBar.visibility = View.VISIBLE
                if (!isCollapsed) {
                    bottomBar.translationY = 0f
                }
            }
        }

    fun onScrollDelta(dyPx: Float) {
        if (!allowBottomBar) return

        if ((dyPx > 0 && accumulatedDy < 0) || (dyPx < 0 && accumulatedDy > 0)) {
            accumulatedDy = 0f
        }
        accumulatedDy += dyPx

        val now = System.currentTimeMillis()
        if (now - lastToggleTime < toggleCooldownMs) return

        if (!isCollapsed && accumulatedDy >= hideThresholdPx) {
            isCollapsed = true
            accumulatedDy = 0f
            lastToggleTime = now
            // The bar floats above the bottom edge: slide it past its own margin and shadow.
            val h = bottomBar.height.takeIf { it > 0 }?.toFloat() ?: (58f * density)
            val margin = (bottomBar.layoutParams as? android.view.ViewGroup.MarginLayoutParams)?.bottomMargin ?: 0
            bottomBar.animate()
                .translationY(h + margin + 16f * density)
                .setDuration(animDurationMs)
                .setInterpolator(interpolator)
                .start()
        } else if (isCollapsed && accumulatedDy <= showThresholdPx) {
            isCollapsed = false
            accumulatedDy = 0f
            lastToggleTime = now
            bottomBar.animate()
                .translationY(0f)
                .setDuration(animDurationMs)
                .setInterpolator(interpolator)
                .start()
        }
    }

    fun resetVisible() {
        accumulatedDy = 0f
        isCollapsed = false
        bottomBar.animate().cancel()
        bottomBar.visibility = if (allowBottomBar) View.VISIBLE else View.GONE
        bottomBar.translationY = 0f
    }
}
