package com.nirvana.browser.ui.icons

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.util.LruCache
import android.widget.ImageView
import androidx.core.content.ContextCompat
import androidx.core.graphics.drawable.RoundedBitmapDrawableFactory
import com.nirvana.browser.R
import com.nirvana.browser.ui.theme.BrowserPalette
import com.nirvana.browser.ui.theme.Type
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.Collections
import java.util.concurrent.Executors
import androidx.core.graphics.scale
import androidx.core.net.toUri

/**
 * Site logos for shortcuts, search engines, bookmarks and history.
 *
 * Order of preference for a site:
 *  1. A bundled vector logo for a handful of well-known sites (crisp at any size, no network).
 *  2. The site's own icon, fetched once from the site itself and cached on disk:
 *     the largest `<link rel="apple-touch-icon">` / `<link rel="icon">` it declares, then
 *     `/apple-touch-icon.png`, then `/favicon.ico`.
 *  3. A soft letter tile while the icon loads, or if the site has none.
 *
 * Icons are only fetched from the site they belong to; no third-party favicon service.
 */
object SiteIcons {

    private const val MAX_BYTES = 512 * 1024
    private const val TARGET_PX = 144

    private val memory = object : LruCache<String, Bitmap>(64) {}
    private val failed = Collections.synchronizedSet(HashSet<String>())
    private val inFlight = Collections.synchronizedSet(HashSet<String>())
    private val io = Executors.newFixedThreadPool(3)
    private val main = Handler(Looper.getMainLooper())

    /** Bundled logo for a shortcut icon key, or null when the site has none bundled. */
    fun brandRes(key: String?): Int? = when (key) {
        "google" -> R.drawable.ic_site_google
        "youtube" -> R.drawable.ic_site_youtube
        "github" -> R.drawable.ic_site_github
        "reddit" -> R.drawable.ic_site_reddit
        "hn" -> R.drawable.ic_site_hn
        else -> null
    }

    fun hostOf(url: String): String? = try {
        url.trim().toUri().host?.lowercase()?.removePrefix("www.")?.removePrefix("m.")
            ?.removePrefix("html.")?.takeIf { it.isNotEmpty() }
    } catch (_: Exception) {
        null
    }

    /**
     * Shows the best available logo for [url] in [view] and upgrades it when a fetched icon
     * arrives. Safe to call repeatedly on recycled views: a late result for an old URL is dropped.
     */
    fun bind(
        view: ImageView,
        url: String,
        iconKey: String?,
        title: String,
        palette: BrowserPalette,
        fetch: Boolean = true
    ) {
        val context = view.context
        val host = hostOf(url)
        view.setTag(R.id.siteIconTag, host ?: url)
        view.clearColorFilter()

        brandRes(iconKey ?: host?.let { keyForHost(it) })?.let { res ->
            view.setImageDrawable(ContextCompat.getDrawable(context, res))
            // GitHub's mark is black; flip it to the text colour on dark themes.
            if (palette.isDark && (iconKey == "github" || host == "github.com")) {
                view.setColorFilter(palette.primaryText)
            }
            return
        }
        if (iconKey == "wiki" || host?.endsWith("wikipedia.org") == true) {
            view.setImageDrawable(LetterDrawable("W", 0, palette.primaryText, Typeface.SERIF, 0.78f))
            return
        }

        val cached = host?.let { cachedBitmap(context, it) }
        if (cached != null) {
            view.setImageDrawable(rounded(context, cached))
            return
        }
        view.setImageDrawable(letterTile(title.ifBlank { host ?: "?" }, host ?: title, palette, context))
        if (!fetch || host == null || failed.contains(host)) return
        if (!inFlight.add(host)) {
            // Another view already asked; poll the memory cache when that fetch lands.
            main.postDelayed({ rebindIfCached(view, host) }, 2500)
            return
        }
        val origin = originOf(url) ?: return
        io.execute {
            val bmp = try {
                fetchIcon(context, host, origin)
            } catch (_: Exception) {
                null
            } finally {
                inFlight.remove(host)
            }
            if (bmp == null) {
                failed.add(host)
                return@execute
            }
            main.post {
                if (view.getTag(R.id.siteIconTag) == host) {
                    view.clearColorFilter()
                    view.setImageDrawable(rounded(context, bmp))
                }
            }
        }
    }

    /** The logo for [url] if one is bundled or already cached; never touches the network. */
    fun cached(context: Context, url: String): Drawable? {
        val host = hostOf(url) ?: return null
        brandRes(keyForHost(host))?.let { return ContextCompat.getDrawable(context, it) }
        if (host.endsWith("wikipedia.org")) {
            return LetterDrawable("W", 0, ContextCompat.getColor(context, R.color.text_primary), Typeface.SERIF, 0.78f)
        }
        return cachedBitmap(context, host)?.let { rounded(context, it) }
    }

    private fun rebindIfCached(view: ImageView, host: String) {
        val bmp = memory.get(host) ?: return
        if (view.getTag(R.id.siteIconTag) == host) {
            view.setImageDrawable(rounded(view.context, bmp))
        }
    }

    private fun keyForHost(host: String): String? = when {
        host == "google.com" || host.startsWith("google.") -> "google"
        host == "youtube.com" || host == "youtu.be" -> "youtube"
        host == "github.com" -> "github"
        host == "reddit.com" || host == "old.reddit.com" -> "reddit"
        host == "news.ycombinator.com" -> "hn"
        else -> null
    }

    private fun originOf(url: String): String? = try {
        val uri = url.trim().toUri()
        val scheme = uri.scheme ?: "https"
        // html.duckduckgo.com and similar no-JS mirrors carry no icons; ask the main site.
        "$scheme://${uri.host?.removePrefix("html.")}"
    } catch (_: Exception) {
        null
    }

    private fun dir(context: Context) = File(context.filesDir, "site_icons").apply { mkdirs() }

    private fun cachedBitmap(context: Context, host: String): Bitmap? {
        memory.get(host)?.let { return it }
        val f = File(dir(context), "$host.png")
        if (!f.exists()) return null
        val bmp = BitmapFactory.decodeFile(f.absolutePath) ?: return null
        memory.put(host, bmp)
        return bmp
    }

    private fun rounded(context: Context, bmp: Bitmap): Drawable =
        RoundedBitmapDrawableFactory.create(context.resources, bmp).apply {
            cornerRadius = bmp.width * 0.22f
            setAntiAlias(true)
        }

    // ---- fetching -------------------------------------------------------------------------

    internal data class Candidate(val url: String, val score: Int)

    private fun fetchIcon(context: Context, host: String, origin: String): Bitmap? {
        val candidates = mutableListOf<Candidate>()
        readText("$origin/")?.let { html -> candidates += parseLinkIcons(html, origin) }
        candidates += Candidate("$origin/apple-touch-icon.png", 150)
        candidates += Candidate("$origin/favicon.ico", 16)

        for (c in candidates.sortedByDescending { it.score }.distinctBy { it.url }.take(5)) {
            val bytes = readBytes(c.url) ?: continue
            val bmp = BitmapFactory.decodeByteArray(bytes, 0, bytes.size) ?: continue
            if (bmp.width < 16 || bmp.height < 16) continue
            val scaled = scaleSquare(bmp)
            memory.put(host, scaled)
            try {
                FileOutputStream(File(dir(context), "$host.png")).use {
                    scaled.compress(Bitmap.CompressFormat.PNG, 100, it)
                }
            } catch (_: Exception) {
            }
            return scaled
        }
        return null
    }

    private val linkTag = Regex("<link\\b[^>]*>", RegexOption.IGNORE_CASE)
    private val attr = Regex("([a-zA-Z-]+)\\s*=\\s*(\"[^\"]*\"|'[^']*'|[^\\s>]+)")

    internal fun parseLinkIcons(html: String, origin: String): List<Candidate> {
        val out = mutableListOf<Candidate>()
        for (m in linkTag.findAll(html)) {
            val attrs = attr.findAll(m.value).associate {
                it.groupValues[1].lowercase() to it.groupValues[2].trim('"', '\'')
            }
            val rel = attrs["rel"]?.lowercase() ?: continue
            if (!rel.contains("icon") || rel.contains("mask")) continue
            val href = attrs["href"]?.takeIf { it.isNotBlank() } ?: continue
            if (href.endsWith(".svg", true) || attrs["type"]?.contains("svg") == true) continue
            val size = attrs["sizes"]?.lowercase()?.substringBefore('x')?.toIntOrNull()
            val base = when {
                size != null -> size
                rel.contains("apple-touch-icon") -> 180
                else -> 32
            }
            // Prefer icons near our display size; very large images waste bandwidth.
            val score = if (base > 512) 100 else base
            out += Candidate(resolve(origin, href), score)
        }
        return out
    }

    private fun resolve(origin: String, href: String): String = when {
        href.startsWith("http://") || href.startsWith("https://") -> href
        href.startsWith("//") -> "https:$href"
        href.startsWith("/") -> origin + href
        else -> "$origin/$href"
    }

    private fun open(url: String): HttpURLConnection {
        val conn = URL(url).openConnection() as HttpURLConnection
        conn.connectTimeout = 6000
        conn.readTimeout = 6000
        conn.instanceFollowRedirects = true
        conn.setRequestProperty("User-Agent", "Mozilla/5.0 (Linux; Android 14) Nirvana/1.0")
        conn.setRequestProperty("Accept", "*/*")
        return conn
    }

    private fun readBytes(url: String): ByteArray? {
        val conn = open(url)
        return try {
            if (conn.responseCode !in 200..299) return null
            conn.inputStream.use { input ->
                val buf = ByteArrayOutputStream()
                val chunk = ByteArray(8192)
                while (true) {
                    val n = input.read(chunk)
                    if (n < 0) break
                    buf.write(chunk, 0, n)
                    if (buf.size() > MAX_BYTES) return null
                }
                buf.toByteArray()
            }
        } finally {
            conn.disconnect()
        }
    }

    private fun readText(url: String): String? {
        val conn = open(url)
        conn.setRequestProperty("Accept", "text/html")
        return try {
            if (conn.responseCode !in 200..299) return null
            conn.inputStream.use { input ->
                val buf = ByteArray(160 * 1024)
                var total = 0
                while (total < buf.size) {
                    val n = input.read(buf, total, buf.size - total)
                    if (n < 0) break
                    total += n
                }
                String(buf, 0, total, Charsets.UTF_8)
            }
        } catch (_: Exception) {
            null
        } finally {
            conn.disconnect()
        }
    }

    private fun scaleSquare(src: Bitmap): Bitmap {
        val side = minOf(src.width, src.height)
        val square = if (src.width != src.height) {
            Bitmap.createBitmap(src, (src.width - side) / 2, (src.height - side) / 2, side, side)
        } else src
        return if (side > TARGET_PX) square.scale(TARGET_PX, TARGET_PX) else square
    }

    // ---- letter tiles ---------------------------------------------------------------------

    private val tileHues = listOf(
        0xFFDCE8FA.toInt() to 0xFF2F5FA8.toInt(), // blue
        0xFFDFF0E4.toInt() to 0xFF2C7048.toInt(), // green
        0xFFFBE7CF.toInt() to 0xFF9A5A1C.toInt(), // apricot
        0xFFEDE3F8.toInt() to 0xFF6A4A9A.toInt(), // lilac
        0xFFFBE1E1.toInt() to 0xFFA2403F.toInt(), // rose
        0xFFDDF0F0.toInt() to 0xFF2A6D6D.toInt()  // teal
    )

    fun letterTile(label: String, seed: String, palette: BrowserPalette, context: Context): Drawable {
        val (bg, fg) = tileHues[Math.floorMod(seed.hashCode(), tileHues.size)]
        val letter = label.trim().firstOrNull { it.isLetterOrDigit() }?.uppercase() ?: "•"
        return if (palette.isDark) {
            LetterDrawable(letter, fg and 0x55FFFFFF, bg, Type.face(context, 600), 0.5f)
        } else {
            LetterDrawable(letter, bg, fg, Type.face(context, 600), 0.5f)
        }
    }
}

/** A single glyph on an optional rounded-square background. */
class LetterDrawable(
    private val text: String,
    private val bgColor: Int,
    private val fgColor: Int,
    private val typeface: Typeface,
    private val textScale: Float
) : Drawable() {
    private val bgPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = bgColor }
    private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = fgColor
        this.typeface = this@LetterDrawable.typeface
        textAlign = Paint.Align.CENTER
    }
    private val rect = RectF()
    private val bounds = Rect()

    override fun draw(canvas: Canvas) {
        val b = getBounds()
        rect.set(b)
        if (bgColor != 0) {
            val r = b.width() * 0.26f
            canvas.drawRoundRect(rect, r, r, bgPaint)
        }
        textPaint.textSize = b.height() * textScale
        textPaint.getTextBounds(text, 0, text.length, bounds)
        canvas.drawText(text, rect.centerX(), rect.centerY() + bounds.height() / 2f - bounds.bottom, textPaint)
    }

    override fun setAlpha(alpha: Int) {
        bgPaint.alpha = alpha
        textPaint.alpha = alpha
    }

    override fun setColorFilter(colorFilter: ColorFilter?) {
        textPaint.colorFilter = colorFilter
    }

    @Deprecated("Deprecated in Java")
    override fun getOpacity(): Int = PixelFormat.TRANSLUCENT
    override fun getIntrinsicWidth(): Int = 96
    override fun getIntrinsicHeight(): Int = 96
}
