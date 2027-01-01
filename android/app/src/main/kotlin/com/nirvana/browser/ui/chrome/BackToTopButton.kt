package com.nirvana.browser.ui.chrome

import android.app.Activity
import android.view.Gravity
import android.view.View
import android.view.animation.DecelerateInterpolator
import android.widget.FrameLayout
import android.widget.ImageView
import com.nirvana.browser.R
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette

/**
 * A round "back to top" button that rises in the bottom corner when the reader is far down a
 * long page and starts scrolling back up (the moment they are looking for the top), and
 * sinks away again as they scroll down or get near the top.
 */
class BackToTopButton(
    private val activity: Activity,
    private val host: FrameLayout,
    private val onTap: () -> Unit
) {
    private var shown = false
    private var upAccum = 0f
    private var downAccum = 0f
    private var lastScrollY = 0f
    private var farDown = false

    /** False while the start page, find bar or a full-screen video is up. */
    var enabled: Boolean = true
        set(value) {
            field = value
            if (!value) hide()
        }

    private val button: ImageView = ImageView(activity).apply {
        setImageResource(R.drawable.ic_arrow_up)
        val pad = Ui.dp(activity, 12)
        setPadding(pad, pad, pad, pad)
        elevation = Ui.dp(activity, 8).toFloat()
        contentDescription = "Back to top"
        visibility = View.GONE
        setOnClickListener {
            onTap()
            hide()
        }
        Ui.pressScale(this, 0.9f)
        host.addView(this, FrameLayout.LayoutParams(Ui.dp(activity, 46), Ui.dp(activity, 46), Gravity.BOTTOM or Gravity.END).apply {
            marginEnd = Ui.dp(activity, 18)
            bottomMargin = Ui.dp(activity, 88)
        })
    }

    fun setPalette(p: BrowserPalette) {
        button.background = Ui.rounded(p.surfaceBg, Ui.dp(activity, 23).toFloat(), p.borderColor, Ui.dp(activity, 1))
        button.setColorFilter(p.accentColor)
        Ui.tintShadow(button, p)
    }

    /** Room under the button: above the floating bottom bar, or near the edge without one. */
    fun setBottomMargin(dp: Int) {
        (button.layoutParams as? FrameLayout.LayoutParams)?.let {
            it.bottomMargin = Ui.dp(activity, dp)
            button.layoutParams = it
        }
    }

    /** Each drawn frame's scroll, in CSS pixels, with the viewport's height in CSS pixels. */
    fun onPageScrolled(scrollY: Float, viewportCss: Float) {
        val vh = viewportCss.coerceAtLeast(1f)
        farDown = scrollY > vh * 1.6f
        if (scrollY < vh * 0.6f) hide()
        lastScrollY = scrollY
    }

    /** The finger's movement: positive is scrolling down the page. */
    fun onScrollDelta(dyPx: Float) {
        if (!enabled) return
        if (dyPx < 0) {
            upAccum -= dyPx
            downAccum = 0f
            if (farDown && upAccum > Ui.dp(activity, 28)) show()
        } else if (dyPx > 0) {
            downAccum += dyPx
            upAccum = 0f
            if (downAccum > Ui.dp(activity, 20)) hide()
        }
    }

    private fun show() {
        if (shown || !enabled) return
        shown = true
        button.animate().cancel()
        button.visibility = View.VISIBLE
        button.alpha = 0f
        button.scaleX = 0.6f
        button.scaleY = 0.6f
        button.translationY = Ui.dp(activity, 12).toFloat()
        button.animate().alpha(1f).scaleX(1f).scaleY(1f).translationY(0f)
            .setDuration(220).setInterpolator(DecelerateInterpolator(2f)).start()
    }

    fun hide() {
        upAccum = 0f
        if (!shown) return
        shown = false
        button.animate().cancel()
        button.animate().alpha(0f).scaleX(0.7f).scaleY(0.7f).translationY(Ui.dp(activity, 10).toFloat())
            .setDuration(160).withEndAction { if (!shown) button.visibility = View.GONE }.start()
    }
}
