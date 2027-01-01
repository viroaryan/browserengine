package com.nirvana.browser.ui.pages

import com.nirvana.browser.ui.theme.BrowserPalette
import java.util.Locale

/**
 * The look of Reader view, laid over the engine's plain reader page: comfortable reading
 * type (19px, 1.7 line height, serif body), the app's theme colours (warm paper in light,
 * soft graphite in dark), accent links and quotes, rounded images, and a pill on top that
 * names the site and the reading time.
 */
object ReaderStyle {

    private fun hex(c: Int) = String.format(Locale.ROOT, "#%06X", c and 0xFFFFFF)

    /** Rough reading time at 230 words a minute, at least one minute. */
    fun readingMinutes(html: String): Int {
        val text = html.replace(Regex("<style[\\s\\S]*?</style>", RegexOption.IGNORE_CASE), " ")
            .replace(Regex("<[^>]+>"), " ")
        val words = text.split(Regex("\\s+")).count { it.any(Char::isLetterOrDigit) }
        return ((words + 229) / 230).coerceAtLeast(1)
    }

    fun css(p: BrowserPalette): String {
        val bg = if (p.isDark) "#16171B" else "#FBFAF7"
        val text = if (p.isDark) "#E7E8EC" else "#1D2433"
        val sub = hex(p.secondaryText)
        val accent = hex(p.accentColor)
        val soft = hex(p.accentSoftBg)
        val rule = hex(p.borderColor)
        return """
            body { padding: 26px 22px 140px !important; background-color: $bg !important; color: $text !important;
                   font-family: serif; font-size: 19px !important; line-height: 1.72 !important; }
            h1 { font-family: sans-serif; font-size: 30px !important; line-height: 1.22 !important; color: $text !important;
                 font-weight: 700; margin-top: 8px !important; margin-bottom: 22px !important; }
            h2 { font-family: sans-serif; font-size: 22px !important; line-height: 1.3; color: $text !important;
                 font-weight: 700; margin-top: 30px !important; margin-bottom: 10px !important; }
            h3 { font-family: sans-serif; font-size: 19px; color: $text; font-weight: 600; margin-top: 24px; margin-bottom: 8px; }
            p { margin-top: 14px !important; margin-bottom: 14px !important; }
            a { color: $accent; text-decoration: none; }
            img { max-width: 100%; height: auto; border-radius: 14px; margin-top: 10px; margin-bottom: 10px; }
            blockquote { border-left: 3px solid $accent; margin: 20px 0; padding: 2px 0 2px 16px; color: $sub; }
            hr { border: 0; border-top: 1px solid $rule; margin: 28px 0; }
            li { margin-top: 6px; margin-bottom: 6px; }
            figcaption { font-family: sans-serif; font-size: 14px !important; color: $sub !important; margin-top: 2px; }
            .reader-byline { font-family: sans-serif; font-size: 14px !important; color: $sub !important; margin-top: -10px !important; margin-bottom: 18px !important; }
            pre { font-size: 14px; overflow-x: auto; padding: 12px; border-radius: 10px; background-color: $soft; }
            .reader-badge { display: inline-block; font-family: sans-serif; font-size: 12px !important; font-weight: 600 !important;
                            color: $accent !important; background-color: $soft; padding: 6px 12px; border-radius: 14px;
                            margin-bottom: 14px !important; letter-spacing: 0.02em; }
        """.trimIndent()
    }

    /** The engine's reader page with this style and a friendlier badge. */
    fun apply(readerHtml: String, p: BrowserPalette, host: String?): String {
        val mins = readingMinutes(readerHtml)
        val badge = listOfNotNull("Reader view", host, "$mins min read").joinToString(" · ")
        val styled = readerHtml.replaceFirst("</head>", "<style>${css(p)}</style></head>")
        return styled.replaceFirst("NIRVANA READER VIEW", badge)
    }
}
