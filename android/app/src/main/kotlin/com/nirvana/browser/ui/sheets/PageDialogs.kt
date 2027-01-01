package com.nirvana.browser.ui.sheets

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.text.InputType
import android.view.Gravity
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import androidx.appcompat.app.AlertDialog
import com.nirvana.browser.R
import com.nirvana.browser.data.BrowserTab
import com.nirvana.browser.engine.FrameMetrics
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.TextRole
import com.nirvana.browser.ui.theme.Type

/** Site information and tracker blocking sheets, plus the small add-shortcut and clear-data dialogs. */
object PageDialogs {

    fun showSiteSecurity(
        activity: Activity,
        tab: BrowserTab,
        jsEnabled: Boolean,
        palette: BrowserPalette,
        metrics: FrameMetrics? = null,
        onOpenShield: () -> Unit = {}
    ) {
        val p = palette
        val host = SiteIcons.hostOf(tab.url) ?: tab.url
        val isHttps = tab.url.startsWith("https://")
        val f = BrowserListsSheet.frame(activity, p, host)

        val head = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(Ui.dp(activity, 20), 0, Ui.dp(activity, 20), Ui.dp(activity, 12))
        }
        val tile = android.widget.FrameLayout(activity).apply {
            background = Ui.rounded(p.controlBg, Ui.dp(activity, 12).toFloat())
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 40), Ui.dp(activity, 40)).apply {
                marginEnd = Ui.dp(activity, 12)
            }
        }
        val logo = ImageView(activity).apply {
            layoutParams = android.widget.FrameLayout.LayoutParams(Ui.dp(activity, 22), Ui.dp(activity, 22), Gravity.CENTER)
        }
        SiteIcons.bind(logo, tab.url, null, tab.title, p, fetch = false)
        tile.addView(logo)
        head.addView(tile)
        head.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText, tab.title.ifBlank { host }, 2).apply {
            layoutParams = LinearLayout.LayoutParams(0, android.view.ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        })
        f.body.addView(head)

        // The connection's state as a coloured banner: green when encrypted, red when not.
        val ok = p.shieldColor
        val tint = if (isHttps) ok else p.dangerColor
        val banner = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = Ui.rounded(androidx.core.graphics.ColorUtils.setAlphaComponent(tint, if (p.isDark) 0x2E else 0x1C), Ui.dp(activity, 20).toFloat())
            setPadding(Ui.dp(activity, 14), Ui.dp(activity, 14), Ui.dp(activity, 16), Ui.dp(activity, 14))
            layoutParams = LinearLayout.LayoutParams(android.view.ViewGroup.LayoutParams.MATCH_PARENT, android.view.ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                setMargins(Ui.dp(activity, 16), 0, Ui.dp(activity, 16), Ui.dp(activity, 8))
            }
        }
        banner.addView(android.widget.FrameLayout(activity).apply {
            background = Ui.oval(tint)
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 40), Ui.dp(activity, 40)).apply { marginEnd = Ui.dp(activity, 14) }
            addView(ImageView(activity).apply {
                setImageResource(if (isHttps) R.drawable.ic_lock else R.drawable.ic_lock_open)
                setColorFilter(android.graphics.Color.WHITE)
                layoutParams = android.widget.FrameLayout.LayoutParams(Ui.dp(activity, 20), Ui.dp(activity, 20), Gravity.CENTER)
            })
        })
        val bannerText = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, android.view.ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        bannerText.addView(Ui.text(activity, TextRole.BODY_STRONG, if (isHttps) p.primaryText else p.dangerColor,
            if (isHttps) "Connection is secure" else "Connection is not secure"))
        bannerText.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText,
            if (isHttps) "Information you send to this site is encrypted in transit."
            else "Don't enter passwords or payment details on this site.").apply { setPadding(0, Ui.dp(activity, 3), 0, 0) })
        banner.addView(bannerText)
        f.body.addView(banner)

        f.body.addView(Ui.row(
            activity, p, R.drawable.ic_code,
            if (jsEnabled) "JavaScript is on" else "JavaScript is off",
            "Change this in Settings, under Sites.",
            iconWell = Ui.Wells.ORANGE
        ))
        f.body.addView(Ui.row(
            activity, p, R.drawable.ic_desktop,
            if (tab.desktopMode) "Showing the desktop site" else "Showing the mobile site",
            iconWell = Ui.Wells.BLUE
        ))
        if (metrics != null) {
            f.body.addView(Ui.row(
                activity, p, R.drawable.ic_info,
                "How Nirvana drew this page",
                "Parse %.0f ms · Style %.0f ms · Layout %.0f ms · Paint %.0f ms".format(
                    metrics.parseMs, metrics.styleMs, metrics.layoutMs, metrics.rasterMs
                ),
                iconWell = Ui.Wells.INDIGO
            ))
        }
        f.body.addView(Ui.insetDivider(activity, p, 0).apply {
            (layoutParams as LinearLayout.LayoutParams).setMargins(0, Ui.dp(activity, 6), 0, Ui.dp(activity, 6))
        })
        f.body.addView(Ui.row(activity, p, R.drawable.ic_shield, "Ad and tracker blocking", trailing = Ui.valueTrailing(activity, p, null), iconWell = Ui.Wells.GREEN) {
            f.dialog.dismiss()
            onOpenShield()
        })
        f.body.addView(Ui.row(activity, p, R.drawable.ic_copy, "Copy link", iconWell = Ui.Wells.SLATE) {
            val cm = activity.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
            cm.setPrimaryClip(ClipData.newPlainText("URL", tab.url))
            (activity.findViewById<android.view.View>(android.R.id.content) as? android.widget.FrameLayout)?.let {
                com.nirvana.browser.ui.chrome.NoticePill(activity, it).show("Link copied", p)
            }
            f.dialog.dismiss()
        })
        f.dialog.show()
    }

    fun showShieldStatus(
        activity: Activity,
        adBlockEnabled: Boolean,
        blockedCount: Long,
        palette: BrowserPalette,
        onToggleAdBlock: (Boolean) -> Unit,
        onResetCount: () -> Unit = {}
    ) {
        val p = palette
        val f = BrowserListsSheet.frame(activity, p, "Ad and tracker blocking")

        val hero = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(Ui.dp(activity, 24), Ui.dp(activity, 8), Ui.dp(activity, 24), Ui.dp(activity, 16))
        }
        // The count inside a shield badge: a green ring when blocking is on, grey when off.
        val ringColor = if (adBlockEnabled) p.shieldColor else p.secondaryText
        val badge = android.widget.FrameLayout(activity).apply {
            background = android.graphics.drawable.GradientDrawable().apply {
                shape = android.graphics.drawable.GradientDrawable.OVAL
                setColor(androidx.core.graphics.ColorUtils.setAlphaComponent(ringColor, if (p.isDark) 0x2A else 0x18))
                setStroke(Ui.dp(activity, 3), ringColor)
            }
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 132), Ui.dp(activity, 132)).apply {
                bottomMargin = Ui.dp(activity, 10)
            }
        }
        val badgeCol = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            layoutParams = android.widget.FrameLayout.LayoutParams(
                android.view.ViewGroup.LayoutParams.WRAP_CONTENT, android.view.ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER
            )
        }
        badgeCol.addView(Ui.icon(activity, if (adBlockEnabled) R.drawable.ic_shield else R.drawable.ic_shield_off, 22, ringColor))
        val count = Ui.text(activity, TextRole.DISPLAY, p.primaryText, blockedCount.toString()).apply {
            gravity = Gravity.CENTER
            setPadding(0, Ui.dp(activity, 2), 0, 0)
        }
        badgeCol.addView(count)
        badge.addView(badgeCol)
        hero.addView(badge)
        hero.addView(Ui.text(activity, TextRole.SUPPORTING, p.secondaryText,
            if (blockedCount == 1L) "request blocked on this tab" else "requests blocked on this tab").apply {
            setPadding(0, Ui.dp(activity, 4), 0, 0)
        })
        f.body.addView(hero)

        var enabled = adBlockEnabled
        val sw = Ui.switch(activity, p, enabled)
        f.body.addView(Ui.row(activity, p, R.drawable.ic_shield, "Block ads and trackers",
            "Nirvana checks each request against its filter list before downloading it, and hides ad slots on the page.",
            sw, iconWell = Ui.Wells.GREEN) {
            enabled = !enabled
            sw.isChecked = enabled
            onToggleAdBlock(enabled)
        })
        f.body.addView(Ui.row(activity, p, R.drawable.ic_refresh, "Reset the count", iconWell = Ui.Wells.SLATE) {
            onResetCount()
            count.text = "0"
        })
        f.dialog.show()
    }

    /**
     * Add to start page as a sheet: a live preview tile of the shortcut (its logo and name as
     * typed), rounded Name and Web address fields, and a gradient Add button.
     */
    fun showAddShortcutSheet(
        activity: Activity,
        palette: BrowserPalette,
        prefillTitle: String = "",
        prefillUrl: String = "",
        onAdd: (title: String, normalizedUrl: String) -> Unit
    ) {
        val p = palette
        fun dp(v: Int) = Ui.dp(activity, v)
        val f = BrowserListsSheet.frame(activity, p, "Add to start page")
        fun normalize(raw: String) = raw.trim().let { if (it.isEmpty() || it.contains("://")) it else "https://$it" }

        val tileIcon = ImageView(activity).apply {
            layoutParams = android.widget.FrameLayout.LayoutParams(dp(30), dp(30), Gravity.CENTER)
        }
        val tileLabel = Ui.text(activity, TextRole.CAPTION, p.primaryText, "", 1).apply {
            gravity = Gravity.CENTER
            setPadding(0, dp(8), 0, 0)
        }
        val preview = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(0, dp(4), 0, dp(14))
            addView(android.widget.FrameLayout(activity).apply {
                background = Ui.rounded(p.surfaceBg, dp(20).toFloat(), p.borderColor, maxOf(1, Ui.dp(activity, 0.7f)))
                elevation = dp(3).toFloat()
                Ui.tintShadow(this, p)
                layoutParams = LinearLayout.LayoutParams(dp(64), dp(64))
                addView(tileIcon)
            })
            addView(tileLabel, LinearLayout.LayoutParams(dp(120), android.view.ViewGroup.LayoutParams.WRAP_CONTENT))
        }
        f.body.addView(preview)

        fun field(hint: String, value: String, uri: Boolean): EditText = EditText(activity).apply {
            this.hint = hint
            setText(value)
            setSingleLine()
            if (uri) inputType = InputType.TYPE_TEXT_VARIATION_URI or InputType.TYPE_CLASS_TEXT
            Type.apply(this, TextRole.BODY)
            setTextColor(p.primaryText)
            setHintTextColor(p.secondaryText)
            background = Ui.rounded(p.controlBg, dp(16).toFloat())
            setPadding(dp(16), 0, dp(16), 0)
            layoutParams = LinearLayout.LayoutParams(android.view.ViewGroup.LayoutParams.MATCH_PARENT, dp(52)).apply {
                setMargins(dp(16), 0, dp(16), dp(10))
            }
        }
        val etTitle = field("Name", prefillTitle, uri = false)
        val etUrl = field("Web address", prefillUrl, uri = true)
        f.body.addView(etTitle)
        f.body.addView(etUrl)

        fun refreshPreview() {
            val url = normalize(etUrl.text.toString())
            val host = SiteIcons.hostOf(url)
            tileLabel.text = etTitle.text.toString().trim().ifEmpty { host ?: "Shortcut" }
            if (host != null) {
                SiteIcons.bind(tileIcon, url, null, tileLabel.text.toString(), p, fetch = false)
            } else {
                tileIcon.setImageResource(R.drawable.ic_globe)
                tileIcon.setColorFilter(p.secondaryText)
            }
        }
        val watcher = object : android.text.TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
            override fun onTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) {}
            override fun afterTextChanged(s: android.text.Editable?) = refreshPreview()
        }
        etTitle.addTextChangedListener(watcher)
        etUrl.addTextChangedListener(watcher)
        refreshPreview()

        val radius = dp(26).toFloat()
        f.body.addView(Ui.text(activity, TextRole.BODY_STRONG, p.onAccent, "Add").apply {
            gravity = Gravity.CENTER
            background = Ui.ripple(p, Ui.accentGradient(p, radius), radius)
            layoutParams = LinearLayout.LayoutParams(android.view.ViewGroup.LayoutParams.MATCH_PARENT, dp(52)).apply {
                setMargins(dp(16), dp(6), dp(16), dp(8))
            }
            isClickable = true
            setOnClickListener {
                val finalUrl = normalize(etUrl.text.toString())
                if (finalUrl.isEmpty()) {
                    etUrl.error = "Enter a web address"
                    return@setOnClickListener
                }
                val finalTitle = etTitle.text.toString().trim().ifEmpty { SiteIcons.hostOf(finalUrl) ?: finalUrl }
                f.dialog.dismiss()
                onAdd(finalTitle, finalUrl)
            }
        })
        f.dialog.show()
    }

    /**
     * Clear browsing data, as a sheet: a red trash badge, what goes and what stays, and a red
     * Clear data button next to Cancel. [palette] null falls back to the plain dialog.
     */
    fun showClearDataConfirm(activity: Activity, palette: BrowserPalette? = null, onConfirm: () -> Unit) {
        val p = palette
        if (p == null) {
            AlertDialog.Builder(activity)
                .setTitle("Clear browsing data?")
                .setMessage("This deletes your history, cookies, site storage and cached images. Bookmarks and shortcuts stay.")
                .setPositiveButton("Clear data") { _, _ -> onConfirm() }
                .setNegativeButton("Cancel", null)
                .show()
            return
        }
        fun dp(v: Int) = Ui.dp(activity, v)
        val f = BrowserListsSheet.frame(activity, p, "Clear browsing data?")
        val hero = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(dp(24), dp(4), dp(24), dp(12))
        }
        hero.addView(android.widget.FrameLayout(activity).apply {
            background = Ui.oval(androidx.core.graphics.ColorUtils.setAlphaComponent(p.dangerColor, if (p.isDark) 0x33 else 0x1F))
            layoutParams = LinearLayout.LayoutParams(dp(76), dp(76))
            addView(ImageView(activity).apply {
                setImageResource(R.drawable.ic_trash)
                setColorFilter(p.dangerColor)
                layoutParams = android.widget.FrameLayout.LayoutParams(dp(32), dp(32), Gravity.CENTER)
            })
        })
        f.body.addView(hero)
        fun line(icon: Int, text: String, tint: Int) {
            f.body.addView(LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(dp(24), dp(6), dp(24), dp(6))
                addView(Ui.icon(activity, icon, 18, tint).apply {
                    (layoutParams as LinearLayout.LayoutParams).marginEnd = dp(12)
                })
                addView(Ui.text(activity, TextRole.BODY, p.primaryText, text))
            })
        }
        line(R.drawable.ic_close, "History", p.dangerColor)
        line(R.drawable.ic_close, "Cookies and site storage", p.dangerColor)
        line(R.drawable.ic_close, "Cached images and files", p.dangerColor)
        line(R.drawable.ic_check, "Bookmarks and shortcuts stay", p.shieldColor)

        val buttons = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            setPadding(dp(16), dp(16), dp(16), dp(6))
        }
        val r = dp(26).toFloat()
        buttons.addView(Ui.text(activity, TextRole.BODY_STRONG, p.primaryText, "Cancel").apply {
            gravity = Gravity.CENTER
            background = Ui.ripple(p, Ui.rounded(p.controlBg, r), r)
            layoutParams = LinearLayout.LayoutParams(0, dp(52), 1f).apply { marginEnd = dp(10) }
            isClickable = true
            setOnClickListener { f.dialog.dismiss() }
        })
        buttons.addView(Ui.text(activity, TextRole.BODY_STRONG, android.graphics.Color.WHITE, "Clear data").apply {
            gravity = Gravity.CENTER
            background = Ui.ripple(p, Ui.rounded(p.dangerColor, r), r)
            layoutParams = LinearLayout.LayoutParams(0, dp(52), 1f)
            isClickable = true
            setOnClickListener {
                f.dialog.dismiss()
                onConfirm()
            }
        })
        f.body.addView(buttons)
        f.dialog.show()
    }
}
