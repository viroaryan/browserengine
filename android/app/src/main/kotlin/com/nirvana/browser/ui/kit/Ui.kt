package com.nirvana.browser.ui.kit

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.Window
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.widget.SwitchCompat
import androidx.core.content.ContextCompat
import androidx.core.graphics.ColorUtils
import com.nirvana.browser.R
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole
import com.nirvana.browser.ui.theme.Type
import androidx.core.graphics.drawable.toDrawable

/**
 * Small view kit shared by the start page, menus and settings so every surface uses the
 * same spacing, radii, ripples, switches and type.
 */
object Ui {

    fun dp(context: Context, value: Float): Int =
        (value * context.resources.displayMetrics.density + 0.5f).toInt()

    fun dp(context: Context, value: Int): Int = dp(context, value.toFloat())

    /**
     * Paints the status and navigation bars. From Android 15 (API 35) apps are drawn
     * edge to edge and the window ignores bar colours: the bars show whatever the
     * layout draws behind them, so the colours only need setting on older releases.
     * A null colour leaves that bar as it is.
     */
    fun setSystemBarColors(window: Window, status: Int?, navigation: Int?) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM) return
        @Suppress("DEPRECATION")
        run {
            if (status != null) window.statusBarColor = status
            if (navigation != null) window.navigationBarColor = navigation
        }
    }

    /** Page background behind grouped cards (a step darker than the cards in light themes). */
    fun groupedPageBg(p: BrowserPalette): Int = when {
        p.isIncognito -> p.barBg
        p.isDark -> p.barBg
        p.resolvedMode == "paper" -> 0xFFF0F2F7.toInt()
        else -> 0xFFF3F5F9.toInt()
    }

    fun rounded(fill: Int, radiusPx: Float, stroke: Int = 0, strokePx: Int = 0): GradientDrawable =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = radiusPx
            setColor(fill)
            if (strokePx > 0) setStroke(strokePx, stroke)
        }

    /**
     * Tints a raised view's shadow with the accent (API 28+), so cards cast a soft coloured
     * glow instead of grey. Dark themes keep a darker shadow.
     */
    fun tintShadow(view: View, p: BrowserPalette) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return
        val c = if (p.isDark) Color.BLACK else p.accentColor
        view.outlineSpotShadowColor = ColorUtils.setAlphaComponent(c, if (p.isDark) 0xCC else 0x66)
        view.outlineAmbientShadowColor = ColorUtils.setAlphaComponent(c, if (p.isDark) 0x88 else 0x33)
    }

    /** A soft round glow: [color] at the centre fading to transparent at the edge. */
    fun halo(color: Int, radiusPx: Float): GradientDrawable = GradientDrawable().apply {
        shape = GradientDrawable.OVAL
        gradientType = GradientDrawable.RADIAL_GRADIENT
        gradientRadius = radiusPx
        colors = intArrayOf(color, ColorUtils.setAlphaComponent(color, 0))
    }

    /** The accent's second stop: violet, used with [BrowserPalette.accentColor] in gradients. */
    fun accentEnd(p: BrowserPalette): Int {
        if (p.isIncognito) return 0xFFE0A3FF.toInt()
        val a = com.nirvana.browser.ui.theme.BrowserTheme.accent(p.accentKey)
        return if (p.isDark) a.endDark else a.endLight
    }

    /** A left-to-right accent gradient with rounded corners, for primary buttons. */
    fun accentGradient(p: BrowserPalette, radiusPx: Float): GradientDrawable =
        GradientDrawable(GradientDrawable.Orientation.LEFT_RIGHT, intArrayOf(p.accentColor, accentEnd(p))).apply {
            cornerRadius = radiusPx
        }

    /** Icon-well colours for settings sections, deep enough for a white glyph in every theme. */
    object Wells {
        val BLUE = 0xFF3B82F6.toInt()
        val VIOLET = 0xFF8B5CF6.toInt()
        val GREEN = 0xFF10B981.toInt()
        val ORANGE = 0xFFF59E0B.toInt()
        val RED = 0xFFEF4444.toInt()
        val PINK = 0xFFEC4899.toInt()
        val TEAL = 0xFF14B8A6.toInt()
        val SLATE = 0xFF64748B.toInt()
        val INDIGO = 0xFF6366F1.toInt()
    }

    /** Shrinks [view] slightly while it is pressed and springs it back, for a tactile feel. */
    fun pressScale(view: View, scale: Float = 0.95f) {
        fun to(target: Float, ms: Long) = android.animation.AnimatorSet().apply {
            playTogether(
                android.animation.ObjectAnimator.ofFloat(view, View.SCALE_X, target),
                android.animation.ObjectAnimator.ofFloat(view, View.SCALE_Y, target)
            )
            duration = ms
            interpolator = android.view.animation.DecelerateInterpolator()
        }
        view.stateListAnimator = android.animation.StateListAnimator().apply {
            addState(intArrayOf(android.R.attr.state_pressed), to(scale, 90))
            addState(intArrayOf(), to(1f, 180))
        }
    }

    fun oval(fill: Int): GradientDrawable = GradientDrawable().apply {
        shape = GradientDrawable.OVAL
        setColor(fill)
    }

    /** Ripple in the palette's ink, clipped to [radiusPx] (or unbounded when negative). */
    fun ripple(p: BrowserPalette, content: Drawable? = null, radiusPx: Float = 0f): Drawable {
        val ink = ColorUtils.setAlphaComponent(p.primaryText, if (p.isDark) 0x24 else 0x16)
        val mask = if (radiusPx < 0) null else rounded(Color.WHITE, radiusPx)
        return RippleDrawable(ColorStateList.valueOf(ink), content, mask ?: if (content == null) null else Color.WHITE.toDrawable())
    }

    fun text(
        context: Context,
        role: TextRole,
        color: Int,
        value: CharSequence = "",
        maxLines: Int = 0
    ): TextView = TextView(context).apply {
        Type.apply(this, role)
        setTextColor(color)
        text = value
        if (maxLines > 0) {
            this.maxLines = maxLines
            ellipsize = TextUtils.TruncateAt.END
        }
    }

    fun icon(context: Context, res: Int, sizeDp: Int, tint: Int?): ImageView = ImageView(context).apply {
        setImageDrawable(ContextCompat.getDrawable(context, res))
        if (tint != null) setColorFilter(tint)
        layoutParams = LinearLayout.LayoutParams(dp(context, sizeDp), dp(context, sizeDp))
        scaleType = ImageView.ScaleType.FIT_CENTER
    }

    fun switch(context: Context, p: BrowserPalette, checked: Boolean): SwitchCompat =
        SwitchCompat(context).apply {
            isChecked = checked
            showText = false
            // Drawables first: SwitchCompat only tints the drawable it holds when the tint is set.
            thumbDrawable = ContextCompat.getDrawable(context, R.drawable.switch_thumb)
            trackDrawable = ContextCompat.getDrawable(context, R.drawable.switch_track)
            val states = arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf())
            thumbTintList = ColorStateList(
                states,
                intArrayOf(Color.WHITE, if (p.isDark) 0xFFC9CDD6.toInt() else Color.WHITE)
            )
            trackTintList = ColorStateList(
                states,
                intArrayOf(p.accentColor, if (p.isDark) 0xFF3A3E47.toInt() else 0xFFCDD4DF.toInt())
            )
            switchMinWidth = dp(context, 48)
            switchPadding = 0
            minHeight = 0
            minimumHeight = 0
            // The row handles taps; the switch only shows state.
            isClickable = false
            isFocusable = false
        }

    /** White (or surface) rounded group for settings and menu sections. */
    fun card(context: Context, p: BrowserPalette): LinearLayout = LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        background = rounded(p.surfaceBg, dp(context, 20).toFloat())
        clipToOutline = true
        layoutParams = LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT,
            ViewGroup.LayoutParams.WRAP_CONTENT
        )
    }

    fun insetDivider(context: Context, p: BrowserPalette, startDp: Int): View = View(context).apply {
        setBackgroundColor(p.borderColor)
        layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, maxOf(1, dp(context, 0.7f))).apply {
            marginStart = dp(context, startDp)
        }
    }

    /**
     * A list row: optional leading icon in a soft square, title, optional supporting line,
     * optional trailing view.
     */
    fun row(
        context: Context,
        p: BrowserPalette,
        iconRes: Int?,
        title: String,
        subtitle: String? = null,
        trailing: View? = null,
        titleColor: Int = p.primaryText,
        iconTint: Int = p.primaryText,
        enabled: Boolean = true,
        iconWell: Int? = null,
        onClick: (() -> Unit)? = null
    ): LinearLayout = LinearLayout(context).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = dp(context, if (subtitle == null) 54 else 64)
        setPadding(dp(context, 16), dp(context, 10), dp(context, 16), dp(context, 10))
        alpha = if (enabled) 1f else 0.38f
        if (onClick != null && enabled) {
            background = ripple(p)
            isClickable = true
            setOnClickListener { onClick() }
        }
        if (iconRes != null && iconWell != null) {
            // Settings style: a white glyph on a small coloured rounded square.
            val well = android.widget.FrameLayout(context).apply {
                background = rounded(iconWell, dp(context, 9).toFloat())
                layoutParams = LinearLayout.LayoutParams(dp(context, 32), dp(context, 32)).apply {
                    marginEnd = dp(context, 16)
                }
            }
            well.addView(ImageView(context).apply {
                setImageDrawable(ContextCompat.getDrawable(context, iconRes))
                setColorFilter(Color.WHITE)
                scaleType = ImageView.ScaleType.FIT_CENTER
                layoutParams = android.widget.FrameLayout.LayoutParams(dp(context, 18), dp(context, 18), Gravity.CENTER)
            })
            addView(well)
        } else if (iconRes != null) {
            addView(icon(context, iconRes, 22, iconTint).apply {
                (layoutParams as LinearLayout.LayoutParams).marginEnd = dp(context, 16)
            })
        }
        val col = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        col.addView(text(context, TextRole.BODY, titleColor, title, 2))
        if (!subtitle.isNullOrEmpty()) {
            col.addView(text(context, TextRole.SUPPORTING, p.secondaryText, subtitle, 3).apply {
                setPadding(0, dp(context, 3), 0, 0)
                setLineSpacing(0f, 1.15f)
            })
        }
        addView(col)
        if (trailing != null) {
            val lp = trailing.layoutParams as? LinearLayout.LayoutParams
                ?: LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT
                )
            lp.marginStart = dp(context, 12)
            addView(trailing, lp)
        }
    }

    /** Muted value text with a chevron, for rows that open a choice. */
    fun valueTrailing(context: Context, p: BrowserPalette, value: String?): LinearLayout =
        LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            if (!value.isNullOrEmpty()) addView(text(context, TextRole.SUPPORTING, p.secondaryText, value, 1))
            addView(icon(context, R.drawable.ic_chevron_right, 18, p.secondaryText).apply {
                (layoutParams as LinearLayout.LayoutParams).marginStart = dp(context, 4)
            })
        }
}
