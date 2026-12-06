package com.nirvana.browser.ui.tabs

import android.app.Activity
import android.graphics.Color
import android.graphics.Typeface
import android.net.Uri
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.content.ContextCompat
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.ui.chrome.DrawableFactory
import com.nirvana.browser.ui.theme.BrowserPalette
import java.util.Locale

/**
 * Chrome/Firefox-style 2-column visual Tab Switcher bottom sheet showing live
 * scaled page thumbnails, private-tab shields, active focus rings, and instant
 * single-tap switch or close actions.
 */
object TabSwitcherSheet {

    interface Callbacks {
        fun onSwitchTab(index: Int)
        fun onCloseTab(index: Int)
        fun onNewTab(isIncognito: Boolean)
    }

    fun show(
        activity: Activity,
        tabs: List<BrowserTab>,
        activeIndex: Int,
        palette: BrowserPalette,
        callbacks: Callbacks
    ) {
        val dialog = BottomSheetDialog(activity)
        val view = activity.layoutInflater.inflate(R.layout.sheet_list, null)
        view.findViewById<View>(R.id.listSheetRoot)?.background =
            DrawableFactory.topRoundedBox(activity, palette.surfaceBg, 22f)
        dialog.setOnShowListener {
            dialog.findViewById<View>(com.google.android.material.R.id.design_bottom_sheet)
                ?.setBackgroundColor(Color.TRANSPARENT)
        }

        view.findViewById<ImageView>(R.id.ivSheetHeaderIcon).apply {
            setImageResource(R.drawable.ic_tabs)
            setColorFilter(palette.primaryText)
        }
        view.findViewById<TextView>(R.id.tvSheetTitle).apply {
            text = "${tabs.size} Open Tab${if (tabs.size == 1) "" else "s"}"
            setTextColor(palette.primaryText)
        }

        val btnPrimary = view.findViewById<TextView>(R.id.btnSheetActionPrimary)
        btnPrimary.visibility = View.VISIBLE
        btnPrimary.text = "+ New Tab"
        btnPrimary.setTextColor(Color.WHITE)
        btnPrimary.background = DrawableFactory.filledBox(activity, palette.accentColor, 18f)
        btnPrimary.setOnClickListener {
            dialog.dismiss()
            callbacks.onNewTab(false)
        }

        val btnSecondary = view.findViewById<TextView>(R.id.btnSheetActionSecondary)
        btnSecondary.visibility = View.VISIBLE
        btnSecondary.text = "+ Private"
        btnSecondary.setTextColor(palette.primaryText)
        btnSecondary.background =
            DrawableFactory.strokeBox(activity, palette.controlBg, palette.borderColor, 18f)
        btnSecondary.setOnClickListener {
            dialog.dismiss()
            callbacks.onNewTab(true)
        }

        val container = view.findViewById<LinearLayout>(R.id.sheetListContainer)
        val padH = DrawableFactory.dp(activity, 14)
        val padV = DrawableFactory.dp(activity, 12)
        container.setPadding(padH, padV, padH, padV)

        // Render clean 2-column paired card rows
        val gap = DrawableFactory.dp(activity, 10)
        var i = 0
        while (i < tabs.size) {
            val row = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { bottomMargin = gap }
            }

            row.addView(buildTabCard(activity, tabs[i], i, i == activeIndex, palette, dialog, callbacks))

            val spacer = View(activity).apply {
                layoutParams = LinearLayout.LayoutParams(gap, 1)
            }
            row.addView(spacer)

            if (i + 1 < tabs.size) {
                row.addView(
                    buildTabCard(
                        activity,
                        tabs[i + 1],
                        i + 1,
                        (i + 1) == activeIndex,
                        palette,
                        dialog,
                        callbacks
                    )
                )
            } else {
                // Invisible balanced placeholder for odd tab counts
                row.addView(View(activity).apply {
                    layoutParams = LinearLayout.LayoutParams(0, 1, 1f)
                })
            }

            container.addView(row)
            i += 2
        }

        dialog.setContentView(view)
        dialog.show()
    }

    private fun buildTabCard(
        activity: Activity,
        tab: BrowserTab,
        index: Int,
        isActive: Boolean,
        palette: BrowserPalette,
        dialog: BottomSheetDialog,
        callbacks: Callbacks
    ): View {
        val incogAccent = 0xFF9333EA.toInt()
        val ringColor = when {
            tab.isIncognito && isActive -> incogAccent
            isActive -> palette.accentColor
            else -> palette.borderColor
        }
        val cardFill = if (tab.isIncognito && !palette.isIncognito) {
            0xFF181822.toInt()
        } else {
            palette.surfaceBg
        }
        val cardPrimary = if (tab.isIncognito) 0xFFF8FAFC.toInt() else palette.primaryText
        val cardSecondary = if (tab.isIncognito) 0xFF94A3B8.toInt() else palette.secondaryText
        val cardDivider = if (tab.isIncognito) 0xFF2F2D42.toInt() else palette.borderColor

        val card = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            background = DrawableFactory.strokeBox(
                activity,
                cardFill,
                ringColor,
                cornerDp = 14f,
                strokeDp = if (isActive) 2f else 1f
            )
            clipToOutline = true
            isClickable = true
            isFocusable = true
            setOnClickListener {
                dialog.dismiss()
                callbacks.onSwitchTab(index)
            }
        }

        // 1. Header Strip (badge + title + close button)
        val header = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(
                DrawableFactory.dp(activity, 9),
                DrawableFactory.dp(activity, 6),
                DrawableFactory.dp(activity, 4),
                DrawableFactory.dp(activity, 6)
            )
        }

        val badgeBg = when {
            tab.isIncognito -> incogAccent
            isActive -> palette.accentColor
            else -> palette.controlBg
        }
        val badgeText = when {
            tab.isIncognito -> "P"
            tab.isOnHome -> "N"
            else -> hostInitial(tab.url)
        }
        val badge = TextView(activity).apply {
            text = badgeText
            textSize = 10f
            typeface = Typeface.DEFAULT_BOLD
            gravity = Gravity.CENTER
            setTextColor(if (tab.isIncognito || isActive) Color.WHITE else cardPrimary)
            background = DrawableFactory.circleBadge(badgeBg)
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 20),
                DrawableFactory.dp(activity, 20)
            )
        }
        header.addView(badge)

        val titleText = when {
            tab.isIncognito && tab.isOnHome -> "Private Tab"
            tab.isOnHome -> "Start Page"
            else -> tab.title
        }
        val tvTitle = TextView(activity).apply {
            text = titleText
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(cardPrimary)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginStart = DrawableFactory.dp(activity, 7)
            }
        }
        header.addView(tvTitle)

        val btnClose = ImageView(activity).apply {
            setImageResource(R.drawable.ic_close)
            setColorFilter(cardSecondary)
            setPadding(
                DrawableFactory.dp(activity, 6),
                DrawableFactory.dp(activity, 6),
                DrawableFactory.dp(activity, 6),
                DrawableFactory.dp(activity, 6)
            )
            layoutParams = LinearLayout.LayoutParams(
                DrawableFactory.dp(activity, 28),
                DrawableFactory.dp(activity, 28)
            )
            val rippleAttr = android.util.TypedValue()
            if (activity.theme.resolveAttribute(
                    android.R.attr.selectableItemBackgroundBorderless,
                    rippleAttr,
                    true
                )
            ) {
                setBackgroundResource(rippleAttr.resourceId)
            }
            setOnClickListener {
                dialog.dismiss()
                callbacks.onCloseTab(index)
            }
        }
        header.addView(btnClose)
        card.addView(header)

        // Divider between header & thumbnail frame
        card.addView(View(activity).apply {
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 1)
            setBackgroundColor(cardDivider)
        })

        // 2. Live Page Thumbnail Frame (132dp height)
        val previewBox = FrameLayout(activity).apply {
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                DrawableFactory.dp(activity, 132)
            )
            setBackgroundColor(if (tab.isIncognito) 0xFF111118.toInt() else palette.omniboxBg)
        }

        val thumb = if (!tab.isOnHome) TabThumbnailStore.get(tab.id) else null
        if (thumb != null) {
            val ivThumb = ImageView(activity).apply {
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT
                )
                scaleType = ImageView.ScaleType.CENTER_CROP
                setImageBitmap(thumb)
            }
            previewBox.addView(ivThumb)
        } else {
            val placeholder = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT
                )
            }
            val iconRes = when {
                tab.isIncognito -> R.drawable.ic_incognito
                tab.isOnHome -> R.drawable.ic_nirvana_emblem
                else -> R.drawable.ic_globe
            }
            val icon = ImageView(activity).apply {
                setImageDrawable(ContextCompat.getDrawable(activity, iconRes))
                if (tab.isIncognito || !tab.isOnHome) {
                    setColorFilter(if (tab.isIncognito) incogAccent else palette.accentColor)
                }
                layoutParams = LinearLayout.LayoutParams(
                    DrawableFactory.dp(activity, 30),
                    DrawableFactory.dp(activity, 30)
                )
            }
            placeholder.addView(icon)

            val subLabel = TextView(activity).apply {
                text = when {
                    tab.isIncognito && tab.isOnHome -> "Private Session"
                    tab.isOnHome -> "Nirvana Home"
                    else -> extractHost(tab.url)
                }
                textSize = 11f
                setTextColor(cardSecondary)
                maxLines = 1
                ellipsize = TextUtils.TruncateAt.END
                layoutParams = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { topMargin = DrawableFactory.dp(activity, 6) }
            }
            placeholder.addView(subLabel)
            previewBox.addView(placeholder)
        }
        card.addView(previewBox)

        // 3. Subtle Host Footer
        card.addView(View(activity).apply {
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 1)
            setBackgroundColor(cardDivider)
        })
        val tvHost = TextView(activity).apply {
            text = when {
                tab.isOnHome -> if (tab.isIncognito) "Incognito • Local" else "nirvana://home"
                else -> extractHost(tab.url)
            }
            textSize = 10.5f
            setTextColor(if (isActive) (if (tab.isIncognito) incogAccent else palette.accentColor) else cardSecondary)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            setPadding(
                DrawableFactory.dp(activity, 9),
                DrawableFactory.dp(activity, 5),
                DrawableFactory.dp(activity, 9),
                DrawableFactory.dp(activity, 6)
            )
        }
        card.addView(tvHost)

        return card
    }

    private fun extractHost(rawUrl: String): String {
        val cleaned = rawUrl.trim()
        if (cleaned.isEmpty()) return "new tab"
        return try {
            Uri.parse(cleaned).host?.removePrefix("www.") ?: cleaned
        } catch (_: Exception) {
            cleaned
        }
    }

    private fun hostInitial(rawUrl: String): String {
        val host = extractHost(rawUrl)
        val ch = host.firstOrNull { it.isLetterOrDigit() } ?: 'W'
        return ch.uppercaseChar().toString()
    }
}
