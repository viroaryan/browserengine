package com.nirvana.browser.ui.media

import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.view.TextureView
import android.widget.FrameLayout
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import org.json.JSONObject

/**
 * Plays a page's muted `autoplay` videos (hero loops, GIF-style clips, feed previews)
 * inline, in place on the page, the way a browser does: one muted player per video on
 * screen, on a TextureView laid over the engine's drawing at the video's box.
 *
 * The engine still draws the poster underneath, so a video shows its poster until the first
 * frame arrives and if it can't play. The layer takes no touches: a tap reaches the page,
 * which opens the full player with sound. Each player reports its clock to the page
 * (`__nirvanaMediaTick`), so the page's own controls and events follow it.
 */
@OptIn(UnstableApi::class)
class InlineVideoLayer(
    context: Context,
    /** Engine surface pixels to this layer's pixels. */
    private val surfaceToView: () -> Float,
    /** Runs a script in the current page. */
    private val runScript: (String) -> Unit,
    /** The page's address, sent as Referer, and the Cookie header for a media address. */
    private val pageUrl: () -> String?,
    private val cookieHeader: (String) -> String?,
) : FrameLayout(context) {

    private class Slot(val node: Long, val src: String, val view: TextureView, val player: ExoPlayer) {
        var failed = false
    }

    private val slots = HashMap<Long, Slot>()
    /** Videos that failed to play inline on this page; they keep their poster. */
    private val failedSrc = HashSet<String>()
    private val handler = Handler(Looper.getMainLooper())
    private var lastPage: String? = null

    init {
        isClickable = false
        isFocusable = false
        clipChildren = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    private val ticker = object : Runnable {
        override fun run() {
            for (slot in slots.values) {
                val p = slot.player
                if (slot.failed) continue
                val t = p.currentPosition / 1000.0
                val playing = p.isPlaying
                val ended = p.playbackState == Player.STATE_ENDED
                runScript(
                    "typeof __nirvanaMediaTick==='function'&&__nirvanaMediaTick(-1,$t,$playing,$ended," +
                        JSONObject.quote(slot.src) + ")"
                )
            }
            if (slots.isNotEmpty()) handler.postDelayed(this, TICK_MS)
        }
    }

    /** Applies the engine's current list of on-screen videos (NirvanaEngine.videoLayers). */
    fun update(json: String) {
        val page = pageUrl()
        if (page != lastPage) {
            lastPage = page
            failedSrc.clear()
            releaseAll()
        }
        val layers = runCatching { JSONObject(json).optJSONArray("layers") }.getOrNull()
        val scale = surfaceToView()
        val keep = HashSet<Long>()
        if (layers != null) {
            for (i in 0 until layers.length()) {
                val l = layers.optJSONObject(i) ?: continue
                val src = if (l.isNull("src")) "" else l.optString("src")
                val node = l.optLong("node", -1L)
                val playable = src.startsWith("https://") || src.startsWith("http://")
                // Like Chrome: muted videos may play by themselves; sound needs a tap, which
                // opens the full player.
                val wanted = l.optBoolean("want") && l.optBoolean("muted") && l.optDouble("vis") >= MIN_VISIBLE
                if (node < 0 || !playable || !wanted || src in failedSrc) continue
                val existing = slots[node]
                val slot = if (existing != null && existing.src == src) {
                    existing
                } else {
                    existing?.let { release(it) }
                    if (slots.size >= MAX_PLAYERS) continue
                    create(node, src, l.optBoolean("loop"), l.optDouble("t", 0.0)) ?: continue
                }
                keep += node
                place(slot.view, l, scale)
            }
        }
        for (node in slots.keys.toList()) {
            if (node !in keep) slots[node]?.let { release(it) }
        }
        handler.removeCallbacks(ticker)
        if (slots.isNotEmpty()) handler.postDelayed(ticker, TICK_MS)
    }

    private fun place(view: TextureView, l: JSONObject, scale: Float) {
        val w = (l.optDouble("w") * scale).toInt().coerceAtLeast(1)
        val h = (l.optDouble("h") * scale).toInt().coerceAtLeast(1)
        val lp = view.layoutParams as LayoutParams
        if (lp.width != w || lp.height != h) {
            lp.width = w
            lp.height = h
            view.layoutParams = lp
        }
        view.translationX = (l.optDouble("x") * scale).toFloat()
        view.translationY = (l.optDouble("y") * scale).toFloat()
    }

    private fun create(node: Long, src: String, loop: Boolean, startSec: Double): Slot? {
        return try {
            val http = DefaultHttpDataSource.Factory()
                .setAllowCrossProtocolRedirects(true)
                .setDefaultRequestProperties(
                    buildMap {
                        pageUrl()?.let { put("Referer", it) }
                        cookieHeader(src)?.takeIf { it.isNotBlank() }?.let { put("Cookie", it) }
                    }
                )
            val factory = DefaultMediaSourceFactory(context).setDataSourceFactory(DefaultDataSource.Factory(context, http))
            val player = ExoPlayer.Builder(context).setMediaSourceFactory(factory).build()
            val view = TextureView(context).apply {
                isClickable = false
                isFocusable = false
                // Transparent until the first frame, so the engine's poster shows through.
                alpha = 0f
            }
            addView(view, LayoutParams(1, 1))
            val slot = Slot(node, src, view, player)
            player.setVideoTextureView(view)
            player.volume = 0f
            player.repeatMode = if (loop) Player.REPEAT_MODE_ONE else Player.REPEAT_MODE_OFF
            player.addListener(object : Player.Listener {
                override fun onRenderedFirstFrame() {
                    view.animate().alpha(1f).setDuration(120).start()
                }

                override fun onPlayerError(error: PlaybackException) {
                    slot.failed = true
                    failedSrc += src
                    view.alpha = 0f
                }
            })
            player.setMediaItem(MediaItem.fromUri(Uri.parse(src)), (startSec * 1000).toLong().coerceAtLeast(0L))
            player.playWhenReady = true
            player.prepare()
            slots[node] = slot
            slot
        } catch (e: Exception) {
            failedSrc += src
            null
        }
    }

    private fun release(slot: Slot) {
        slots.remove(slot.node)
        try {
            slot.player.release()
        } catch (_: Exception) {
        }
        removeView(slot.view)
    }

    /** Stops every inline player (tab switch, page change, app in background). */
    fun releaseAll() {
        handler.removeCallbacks(ticker)
        for (slot in slots.values.toList()) release(slot)
    }

    override fun onDetachedFromWindow() {
        releaseAll()
        super.onDetachedFromWindow()
    }

    companion object {
        /** Decoders are limited on phones; more videos on screen keep their posters. */
        private const val MAX_PLAYERS = 3
        private const val MIN_VISIBLE = 0.25
        private const val TICK_MS = 250L
    }
}
