package com.nirvana.browser.ui.chrome

import android.app.Activity
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import com.nirvana.browser.R
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole

/**
 * Short confirmations ("Bookmark saved", "New tab opened") as a rounded pill that rises
 * above the bottom bar and fades away, in the app's own colours, in place of system toasts.
 * A new message replaces the one on screen.
 */
class NoticePill(private val activity: Activity, private val host: FrameLayout) {

    private var pill: LinearLayout? = null
    private var icon: ImageView? = null
    private var label: TextView? = null
    private var actionView: TextView? = null
    private val hide = Runnable { dismiss() }

    fun show(
        text: CharSequence,
        palette: BrowserPalette,
        long: Boolean = false,
        iconRes: Int = R.drawable.ic_check,
        bottomMarginDp: Int = 84,
        actionLabel: String? = null,
        onAction: (() -> Unit)? = null
    ) {
        val p = palette
        fun dp(v: Int) = Ui.dp(activity, v)
        val view = pill ?: LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(14), dp(11), dp(18), dp(11))
            elevation = dp(10).toFloat()
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_YES
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            val iv = ImageView(activity).apply {
                layoutParams = LinearLayout.LayoutParams(dp(18), dp(18)).apply { marginEnd = dp(10) }
            }
            val tv = Ui.text(activity, TextRole.BODY_STRONG, 0, "", 2)
            val act = Ui.text(activity, TextRole.LABEL, 0, "", 1).apply {
                setPadding(dp(16), dp(6), dp(4), dp(6))
                visibility = View.GONE
            }
            addView(iv)
            addView(tv)
            addView(act)
            icon = iv
            label = tv
            actionView = act
            host.addView(this, FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL
            ).apply {
                bottomMargin = dp(84)
                marginStart = dp(24)
                marginEnd = dp(24)
            })
            pill = this
        }
        (view.layoutParams as? FrameLayout.LayoutParams)?.let {
            if (it.bottomMargin != dp(bottomMarginDp)) {
                it.bottomMargin = dp(bottomMarginDp)
                view.layoutParams = it
            }
        }
        // Inverted colours, like a toast: dark pill in light themes, light pill in dark ones.
        val bg = if (p.isDark) 0xFFECEEF2.toInt() else 0xFF1D2233.toInt()
        val ink = if (p.isDark) 0xFF15161B.toInt() else 0xFFFFFFFF.toInt()
        view.background = Ui.rounded(bg, dp(24).toFloat())
        Ui.tintShadow(view, p)
        label?.setTextColor(ink)
        label?.text = text
        icon?.setImageResource(iconRes)
        icon?.setColorFilter(if (p.isDark) p.accentColor.darken() else com.nirvana.browser.ui.theme.BrowserTheme.accent(p.accentKey).dark)
        view.contentDescription = text
        // An optional action at the pill's end, such as Undo, in the accent.
        actionView?.let { a ->
            if (actionLabel != null && onAction != null) {
                a.visibility = View.VISIBLE
                a.text = actionLabel
                a.setTextColor(if (p.isDark) com.nirvana.browser.ui.theme.BrowserTheme.accent(p.accentKey).light
                    else com.nirvana.browser.ui.theme.BrowserTheme.accent(p.accentKey).dark)
                a.contentDescription = actionLabel
                a.setOnClickListener {
                    onAction()
                    dismiss()
                }
            } else {
                a.visibility = View.GONE
                a.setOnClickListener(null)
                a.isClickable = false
            }
        }
        view.bringToFront()

        view.removeCallbacks(hide)
        view.animate().cancel()
        if (view.visibility != View.VISIBLE || view.alpha < 1f) {
            view.visibility = View.VISIBLE
            view.alpha = 0f
            view.translationY = dp(16).toFloat()
            view.scaleX = 0.94f
            view.scaleY = 0.94f
        }
        view.animate().alpha(1f).translationY(0f).scaleX(1f).scaleY(1f).setDuration(200)
            .setInterpolator(android.view.animation.DecelerateInterpolator(2f)).start()
        view.postDelayed(hide, if (actionLabel != null) 4500L else if (long) 3500L else 2000L)
    }

    fun dismiss() {
        val view = pill ?: return
        view.animate().cancel()
        view.animate().alpha(0f).translationY(Ui.dp(activity, 10).toFloat()).setDuration(220)
            .withEndAction { view.visibility = View.GONE }.start()
    }

    private fun Int.darken(): Int = androidx.core.graphics.ColorUtils.blendARGB(this, 0xFF000000.toInt(), 0.35f)
}
