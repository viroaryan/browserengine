package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import com.nirvana.browser.R
import com.nirvana.browser.data.QrCode
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole

/**
 * Share a page: its name and address, a QR code someone nearby can scan with their camera,
 * and buttons to copy the link or send it with another app.
 */
object ShareSheet {

    /** Draws a QR code black on white with its four-module quiet zone, crisp at any size. */
    class QrView(context: Context, private val code: QrCode) : View(context) {
        private val paint = Paint().apply {
            color = Color.BLACK
            isAntiAlias = false
        }

        override fun onDraw(canvas: Canvas) {
            canvas.drawColor(Color.WHITE)
            val total = code.size + 8
            val cell = minOf(width, height) / total.toFloat()
            val ox = (width - cell * total) / 2f + cell * 4
            val oy = (height - cell * total) / 2f + cell * 4
            for (y in 0 until code.size) for (x in 0 until code.size) {
                if (code.isDark(x, y)) {
                    canvas.drawRect(ox + x * cell, oy + y * cell, ox + (x + 1) * cell + 0.5f, oy + (y + 1) * cell + 0.5f, paint)
                }
            }
        }
    }

    fun show(
        activity: Activity,
        p: BrowserPalette,
        title: String,
        url: String,
        onCopy: () -> Unit,
        onShareToApps: () -> Unit,
        onAddToHomeScreen: (() -> Unit)? = null
    ) {
        fun dp(v: Int) = Ui.dp(activity, v)
        val f = BrowserListsSheet.frame(activity, p, "Share")

        val head = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(20), 0, dp(20), dp(8))
        }
        val tile = FrameLayout(activity).apply {
            background = Ui.rounded(p.controlBg, dp(12).toFloat())
            layoutParams = LinearLayout.LayoutParams(dp(40), dp(40)).apply { marginEnd = dp(14) }
        }
        val logo = ImageView(activity).apply { layoutParams = FrameLayout.LayoutParams(dp(24), dp(24), Gravity.CENTER) }
        SiteIcons.bind(logo, url, null, title, p, fetch = false)
        tile.addView(logo)
        head.addView(tile)
        val col = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        col.addView(Ui.text(activity, TextRole.BODY_STRONG, p.primaryText, title.ifBlank { SiteIcons.hostOf(url) ?: url }, 1))
        col.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, url, 1).apply { setPadding(0, dp(2), 0, 0) })
        head.addView(col)
        f.body.addView(head)

        val code = QrCode.encode(url)
        if (code != null) {
            // A white card, so the code scans in dark themes too.
            val card = FrameLayout(activity).apply {
                background = Ui.rounded(Color.WHITE, dp(24).toFloat(), p.borderColor, dp(1))
                elevation = dp(3).toFloat()
                setPadding(dp(8), dp(8), dp(8), dp(8))
                layoutParams = LinearLayout.LayoutParams(dp(236), dp(236)).apply {
                    gravity = Gravity.CENTER_HORIZONTAL
                    topMargin = dp(8)
                    bottomMargin = dp(8)
                }
                contentDescription = "QR code for $url"
            }
            card.addView(QrView(activity, code), FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
            f.body.addView(card)
            f.body.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, "Scan with a phone's camera to open this page").apply {
                gravity = Gravity.CENTER
                setPadding(dp(24), dp(2), dp(24), dp(10))
            })
            card.alpha = 0f
            card.scaleX = 0.92f
            card.scaleY = 0.92f
            card.animate().alpha(1f).scaleX(1f).scaleY(1f).setStartDelay(80).setDuration(260)
                .setInterpolator(android.view.animation.DecelerateInterpolator(2f)).start()
        }

        val buttons = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(dp(16), dp(6), dp(16), dp(10))
        }
        fun button(icon: Int, label: String, primary: Boolean, run: () -> Unit) = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            val r = dp(24).toFloat()
            background = if (primary) Ui.ripple(p, Ui.accentGradient(p, r), r) else Ui.ripple(p, Ui.rounded(p.controlBg, r), r)
            layoutParams = LinearLayout.LayoutParams(0, dp(48), 1f).apply { if (!primary) marginEnd = dp(10) }
            isClickable = true
            contentDescription = label
            setOnClickListener {
                f.dialog.dismiss()
                run()
            }
            val ink = if (primary) p.onAccent else p.primaryText
            addView(ImageView(activity).apply {
                setImageResource(icon)
                setColorFilter(ink)
                layoutParams = LinearLayout.LayoutParams(dp(18), dp(18)).apply { marginEnd = dp(8) }
            })
            addView(Ui.text(activity, TextRole.BODY_STRONG, ink, label, 1))
            Ui.pressScale(this, 0.97f)
        }
        buttons.addView(button(R.drawable.ic_copy, "Copy link", false, onCopy))
        buttons.addView(button(R.drawable.ic_share, "Share to apps", true, onShareToApps))
        f.body.addView(buttons)
        if (onAddToHomeScreen != null) {
            val row = Ui.row(activity, p, R.drawable.ic_home, "Add to phone's home screen",
                "An icon that opens this page in Nirvana", iconWell = Ui.Wells.GREEN) {
                f.dialog.dismiss()
                onAddToHomeScreen()
            }
            row.setPadding(dp(20), row.paddingTop, dp(20), row.paddingBottom)
            f.body.addView(row)
        }
        f.dialog.show()
    }
}
