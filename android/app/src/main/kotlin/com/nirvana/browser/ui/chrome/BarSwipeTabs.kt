package com.nirvana.browser.ui.chrome

import android.annotation.SuppressLint
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import com.nirvana.browser.ui.kit.Ui

/**
 * Swipe sideways along the bottom bar to move to the next or previous tab, as in phone
 * browsers. Taps and long-presses on the bar's buttons work as before: a press only becomes a
 * swipe once the finger has clearly moved sideways, and then the button doesn't fire.
 */
object BarSwipeTabs {

    /** [onSwipe] gets +1 for a swipe to the left (next tab) and -1 to the right (previous). */
    @SuppressLint("ClickableViewAccessibility")
    fun attach(bar: ViewGroup, onSwipe: (direction: Int) -> Unit) {
        val threshold = Ui.dp(bar.context, 56).toFloat()
        var downX = 0f
        var downY = 0f
        var swiping = false
        val listener = View.OnTouchListener { v, e ->
            when (e.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = e.rawX
                    downY = e.rawY
                    swiping = false
                    false
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = e.rawX - downX
                    val dy = e.rawY - downY
                    if (!swiping && Math.abs(dx) > threshold && Math.abs(dx) > Math.abs(dy) * 2) {
                        swiping = true
                        // The button under the finger lets go without firing.
                        val cancel = MotionEvent.obtain(e).apply { action = MotionEvent.ACTION_CANCEL }
                        v.onTouchEvent(cancel)
                        cancel.recycle()
                    }
                    swiping
                }
                MotionEvent.ACTION_UP -> {
                    if (swiping) {
                        swiping = false
                        onSwipe(if (e.rawX < downX) 1 else -1)
                        true
                    } else {
                        false
                    }
                }
                MotionEvent.ACTION_CANCEL -> {
                    val was = swiping
                    swiping = false
                    was
                }
                else -> swiping
            }
        }
        fun walk(v: View) {
            v.setOnTouchListener(listener)
            if (v is ViewGroup) for (i in 0 until v.childCount) walk(v.getChildAt(i))
        }
        walk(bar)
    }
}
