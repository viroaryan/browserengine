package com.nirvana.browser.ui.media

import android.annotation.SuppressLint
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
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.ClippingMediaSource
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.source.MediaSource
import com.nirvana.browser.engine.MseBridge
import com.nirvana.browser.engine.MseOrHttpDataSource
import org.json.JSONObject
import androidx.core.net.toUri

/**
 * Plays a page's muted `autoplay` videos (hero loops, GIF-style clips, feed previews)
 * inline, in place on the page, the way a browser does: one muted player per video on
 * screen, on a TextureView laid over the engine's drawing at the video's box.
 *
 * Two kinds of source play here:
 * - a plain file or stream address (MP4, WebM, HLS, DASH), fetched with the page's cookies;
 * - a page's own streaming player (hls.js, dash.js, Shaka: Media Source Extensions,
 *   `mse:<id>`), read from the engine's MSE store once the page has appended video. Only the
 *   video track is played, since the video is muted.
 *
 * The engine still draws the poster underneath, so a video shows its poster until the first
 * frame arrives and if it can't play. The layer takes no touches: a tap reaches the page,
 * which opens the full player with sound. Each player reports its clock to the page
 * (`__nirvanaMediaTick`), so the page's own controls and events follow it, and a streaming
 * page keeps fetching the next segments. While a full player is open the inline ones pause.
 *
 * Positions are kept in page (CSS) pixels, so the players follow every scrolled frame
 * ([onPageScrolled]) and not only the next list of videos.
 */
@OptIn(UnstableApi::class)
// Built in code with its callbacks, never inflated from XML, so the layout-tool
// constructors would have nothing to connect to.
@SuppressLint("ViewConstructor")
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

    private class Slot(
        val node: Long,
        val src: String,
        /** MediaSource id for a page's streaming player, or -1 for a plain address. */
        val mseId: Long,
        val loop: Boolean,
        val view: TextureView,
        var player: ExoPlayer,
    ) {
        var failed = false
        /** Box: left and top in page pixels, width and height in this layer's pixels. */
        var docX = 0.0
        var docY = 0.0
        var w = 1
        var h = 1
        /** Restarts since the last frame shown. */
        var restarts = 0
    }

    private val slots = HashMap<Long, Slot>()
    /** Videos that failed to play inline on this page; they keep their poster. */
    private val failedSrc = HashSet<String>()
    private val handler = Handler(Looper.getMainLooper())
    private var lastPage: String? = null
    /** The page's render scale and scroll, from the newest list or scrolled frame. */
    private var renderScale = 1.0
    private var scrollX = 0.0
    private var scrollY = 0.0
    private var pausedForFullPlayer = false

    init {
        isClickable = false
        isFocusable = false
        clipChildren = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    private val ticker = object : Runnable {
        override fun run() {
            // A full player is open: it drives the page's clock, so these wait.
            val fullOpen = VideoPlayerDialog.openPlayers > 0
            if (fullOpen != pausedForFullPlayer) {
                pausedForFullPlayer = fullOpen
                for (slot in slots.values) slot.player.playWhenReady = !fullOpen
            }
            if (!fullOpen) {
                for (slot in slots.values) {
                    if (slot.failed) continue
                    val p = slot.player
                    val t = p.currentPosition / 1000.0
                    val playing = p.isPlaying
                    val ended = p.playbackState == Player.STATE_ENDED
                    if (slot.mseId >= 0) {
                        runScript(
                            "typeof __nirvanaMediaTick==='function'&&__nirvanaMediaTick(${slot.mseId},$t," +
                                "${if (playing) 1 else 0},${if (ended) 1 else 0})"
                        )
                    } else {
                        runScript(
                            "typeof __nirvanaMediaTick==='function'&&__nirvanaMediaTick(-1,$t,$playing,$ended," +
                                JSONObject.quote(slot.src) + ")"
                        )
                    }
                }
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
        val root = runCatching { JSONObject(json) }.getOrNull()
        val layers = root?.optJSONArray("layers")
        if (root != null && root.has("scale")) {
            renderScale = root.optDouble("scale", 1.0).takeIf { it > 0.0 } ?: 1.0
            scrollX = root.optDouble("sx", 0.0)
            scrollY = root.optDouble("sy", 0.0)
        }
        val toView = surfaceToView()
        val keep = HashSet<Long>()
        if (layers != null) {
            for (i in 0 until layers.length()) {
                val l = layers.optJSONObject(i) ?: continue
                val src = if (l.isNull("src")) "" else l.optString("src")
                val node = l.optLong("node", -1L)
                val mseId = if (src.startsWith("mse:")) src.substring(4).toLongOrNull() ?: -1L else -1L
                val playable = when {
                    src.startsWith("https://") || src.startsWith("http://") -> true
                    // A streaming player plays once the page has appended video.
                    mseId >= 0 -> l.optBoolean("ready") && l.has("vtrack")
                    else -> false
                }
                // Like Chrome: muted videos may play by themselves; sound needs a tap, which
                // opens the full player.
                val visible = l.optDouble("vis") >= MIN_VISIBLE
                val wanted = l.optBoolean("want") && l.optBoolean("muted") && visible
                if (node < 0 || !playable || !wanted || src in failedSrc) {
                    // A stream that is briefly out of appended video keeps its player.
                    if (mseId >= 0 && wanted && slots[node]?.src == src) keep += node
                    continue
                }
                val existing = slots[node]
                val slot = if (existing != null && existing.src == src) {
                    existing
                } else {
                    existing?.let { release(it) }
                    if (slots.size >= MAX_PLAYERS) continue
                    create(node, src, mseId, l) ?: continue
                }
                keep += node
                slot.w = (l.optDouble("w") * toView).toInt().coerceAtLeast(1)
                slot.h = (l.optDouble("h") * toView).toInt().coerceAtLeast(1)
                if (l.has("dx")) {
                    slot.docX = l.optDouble("dx")
                    slot.docY = l.optDouble("dy")
                } else {
                    // An engine without page positions: derive them from the screen box.
                    slot.docX = l.optDouble("x") / renderScale + scrollX
                    slot.docY = l.optDouble("y") / renderScale + scrollY
                }
                place(slot)
            }
        }
        for (node in slots.keys.toList()) {
            if (node !in keep) slots[node]?.let { release(it) }
        }
        handler.removeCallbacks(ticker)
        if (slots.isNotEmpty()) handler.postDelayed(ticker, TICK_MS)
    }

    /** The page was drawn at a new scroll (CSS pixels): every player moves with it. */
    fun onPageScrolled(sx: Float, sy: Float) {
        scrollX = sx.toDouble()
        scrollY = sy.toDouble()
        for (slot in slots.values) place(slot)
    }

    private fun place(slot: Slot) {
        val view = slot.view
        val lp = view.layoutParams as LayoutParams
        if (lp.width != slot.w || lp.height != slot.h) {
            lp.width = slot.w
            lp.height = slot.h
            view.layoutParams = lp
        }
        val s = renderScale * surfaceToView()
        view.translationX = ((slot.docX - scrollX) * s).toFloat()
        view.translationY = ((slot.docY - scrollY) * s).toFloat()
    }

    private fun create(node: Long, src: String, mseId: Long, l: JSONObject): Slot? {
        var player: ExoPlayer? = null
        return try {
            val view = TextureView(context).apply {
                isClickable = false
                isFocusable = false
                // Transparent until the first frame, so the engine's poster shows through.
                alpha = 0f
            }
            val startSec = l.optDouble("t", 0.0).takeIf { !it.isNaN() && it > 0.0 } ?: 0.0
            val p = newPlayer(src)
            player = p
            val slot = Slot(node, src, mseId, l.optBoolean("loop"), view, p)
            addView(view, LayoutParams(1, 1))
            attach(slot, startSec, l.optInt("vtrack", 0), l.optString("vmime"))
            slots[node] = slot
            slot
        } catch (e: Exception) {
            try {
                player?.release()
            } catch (_: Exception) {
            }
            failedSrc += src
            null
        }
    }

    private fun newPlayer(src: String): ExoPlayer {
        val page = pageUrl()
        val origin = page?.let {
            runCatching {
                val u = it.toUri()
                if (!u.scheme.isNullOrBlank() && !u.authority.isNullOrBlank()) "${u.scheme}://${u.authority}" else null
            }.getOrNull()
        }
        val http = DefaultHttpDataSource.Factory()
            .setUserAgent(VIDEO_UA)
            .setConnectTimeoutMs(8_000)
            .setReadTimeoutMs(12_000)
            .setAllowCrossProtocolRedirects(true)
            .setDefaultRequestProperties(
                buildMap {
                    page?.let { put("Referer", it) }
                    origin?.let { put("Origin", it) }
                    if (src.startsWith("http")) {
                        cookieHeader(src)?.takeIf { it.isNotBlank() }?.let { put("Cookie", it) }
                    }
                }
            )
        val factory = DefaultMediaSourceFactory(context)
            .setDataSourceFactory(MseOrHttpDataSource.Factory(DefaultDataSource.Factory(context, http)))
        val renderers = DefaultRenderersFactory(context)
            .setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
            .setEnableDecoderFallback(true)
        return ExoPlayer.Builder(context, renderers).setMediaSourceFactory(factory).build()
    }

    /** Points the slot's player at its source, from [startSec], and starts it. */
    private fun attach(slot: Slot, startSec: Double, vtrack: Int, vmime: String) {
        val player = slot.player
        player.setVideoTextureView(slot.view)
        player.volume = 0f
        player.repeatMode = if (slot.loop && slot.mseId < 0) Player.REPEAT_MODE_ONE else Player.REPEAT_MODE_OFF
        player.addListener(object : Player.Listener {
            override fun onRenderedFirstFrame() {
                slot.restarts = 0
                slot.view.animate().alpha(1f).setDuration(120).start()
            }

            override fun onPlaybackStateChanged(state: Int) {
                if (state == Player.STATE_ENDED && slot.mseId >= 0 && slot.player === player) streamEnded(slot)
            }

            override fun onPlayerError(error: PlaybackException) {
                if (slot.player !== player) return
                if (slot.mseId >= 0 && slot.restarts < MAX_RESTARTS) {
                    // Streams change quality and codecs midway; start again where it was.
                    val at = player.currentPosition / 1000.0
                    handler.post { restartStream(slot, at) }
                    return
                }
                slot.failed = true
                failedSrc += slot.src
                slot.view.alpha = 0f
            }
        })
        if (slot.mseId >= 0) {
            player.setMediaSource(mseSource(slot.mseId, vtrack, vmime, startSec))
        } else {
            player.setMediaItem(MediaItem.fromUri(slot.src.toUri()), (startSec * 1000).toLong().coerceAtLeast(0L))
        }
        player.playWhenReady = VideoPlayerDialog.openPlayers == 0
        player.prepare()
    }

    /**
     * The video track of a page's MediaSource from the fragment that covers [startSec] (or the
     * first one after it), bounded to the stream's duration when the page declared one, so the
     * clock it reports is media time. Fragments keep their own timestamps.
     */
    private fun mseSource(id: Long, track: Int, mime: String, startSec: Double): MediaSource {
        val sourceFactory = DefaultMediaSourceFactory(context)
            .setDataSourceFactory(MseOrHttpDataSource.Factory(DefaultDataSource.Factory(context)))
        val item = MediaItem.Builder()
            .setUri(MseBridge.uri(id, track, startSec))
            .apply { mime.substringBefore(';').trim().takeIf { it.isNotEmpty() }?.let { setMimeType(it) } }
            .build()
        val base = sourceFactory.createMediaSource(item)
        val duration = streamInfo(id)?.optDouble("duration", -1.0)?.takeIf { !it.isNaN() && it > 0.0 } ?: 0.0
        return if (duration > 0.0) ClippingMediaSource.Builder(base).setEndPositionUs((duration * 1_000_000).toLong()).build() else base
    }

    private fun streamInfo(id: Long): JSONObject? =
        MseBridge.nativeInfo(id)?.let { runCatching { JSONObject(it) }.getOrNull() }

    /**
     * A streaming player's track ended: the page switched quality (a new init segment), the
     * reader ran out of appended data, or the stream is truly over.
     */
    private fun streamEnded(slot: Slot) {
        val info = streamInfo(slot.mseId) ?: return
        val pos = slot.player.currentPosition / 1000.0
        val duration = info.optDouble("duration", -1.0)
        val over = info.optBoolean("ended") && duration > 0.0 && pos >= duration - 0.25
        if (over) {
            if (slot.loop) {
                // The page's own player loops: tell it we're back at the start.
                runScript("typeof __nirvanaMediaTick==='function'&&__nirvanaMediaTick(${slot.mseId},0,1,0)")
                handler.post { restartStream(slot, 0.0) }
            }
            return
        }
        val switchAt = MseBridge.pendingSwitch[slot.mseId] ?: 0.0
        handler.post { restartStream(slot, maxOf(pos, switchAt)) }
    }

    /** Starts a streaming slot again at [at] seconds on a fresh player. */
    private fun restartStream(slot: Slot, at: Double) {
        if (slots[slot.node] !== slot) return
        slot.restarts += 1
        if (slot.restarts > MAX_RESTARTS * 4) return
        val tracks = streamInfo(slot.mseId)?.optJSONArray("tracks") ?: return
        var vtrack = -1
        var vmime = ""
        for (i in 0 until tracks.length()) {
            val t = tracks.optJSONObject(i) ?: continue
            if (t.optString("mime").startsWith("video/")) {
                vtrack = i
                vmime = t.optString("mime")
                break
            }
        }
        if (vtrack < 0) return
        try {
            slot.player.release()
        } catch (_: Exception) {
        }
        slot.player = newPlayer(slot.src)
        attach(slot, at.coerceAtLeast(0.0), vtrack, vmime)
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
        private const val VIDEO_UA =
            "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36"
        /** Decoders are limited on phones; more videos on screen keep their posters. */
        private const val MAX_PLAYERS = 3
        private const val MIN_VISIBLE = 0.25
        private const val TICK_MS = 250L
        /** Errors in a row a stream may recover from by starting again. */
        private const val MAX_RESTARTS = 3
    }
}
