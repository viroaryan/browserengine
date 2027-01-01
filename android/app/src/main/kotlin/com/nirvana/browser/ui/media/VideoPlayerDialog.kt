package com.nirvana.browser.ui.media

import android.app.Activity
import android.app.Dialog
import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.ActivityInfo
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.net.Uri
import android.view.GestureDetector
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.appcompat.app.AlertDialog
import androidx.core.content.ContextCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.annotation.OptIn
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.ClippingMediaSource
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.MergingMediaSource
import androidx.media3.ui.AspectRatioFrameLayout
import androidx.media3.ui.PlayerView
import com.nirvana.browser.R
import com.nirvana.browser.engine.MseBridge
import com.nirvana.browser.engine.MseOrHttpDataSource
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.BrowserTheme
import com.nirvana.browser.ui.theme.TextRole
import com.nirvana.browser.ui.theme.Type
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap
import androidx.core.graphics.drawable.toDrawable
import androidx.core.net.toUri

/**
 * Full-screen player for a page's `<video>` or `<audio>`.
 *
 * The engine draws only a video's poster frame, so a tap hands the media to Media3
 * ExoPlayer, decoded by the phone's codecs:
 *
 * * `mse:<id>` — Media Source Extensions. The page's appended segments live in the
 *   engine's MSE store; every track is streamed through [MseDataSource] and the video
 *   and audio tracks are merged ([MergingMediaSource]), bounded to the stream's
 *   duration ([ClippingMediaSource]). While playing, the player's clock is reported
 *   back to the page every 250 ms (`__nirvanaMediaTick`) so the page's own player keeps
 *   fetching segments, exactly as in a real browser. An adaptive quality switch (a new
 *   init segment) ends the current stream and the source is rebuilt from the switch
 *   time. Reopening the dialog resumes where it was closed.
 * * `blob:` — the page's blob is copied into a fresh MSE store through
 *   `__nirvanaBlobFor` / `__nirvanaMse*`, then played like any MSE source.
 * * http(s) — progressive files (MP4, WebM, MKV, MPEG-TS, FLV, Ogg, MP3, AAC, FLAC)
 *   and adaptive manifests (HLS `.m3u8`, DASH `.mpd`) play directly, with the page's
 *   cookies and referrer. `<track>` subtitles from the page are side-loaded.
 *
 * DRM-protected streams (Widevine L1/L3) are not supported. Anything the player can't
 * open is offered to another app.
 */
object VideoPlayerDialog {

    private const val UA =
        "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36"

    /**
     * How many full players are open. Inline players on the page pause meanwhile, so only
     * one player drives the page's clock and the decoders stay free.
     */
    @Volatile
    var openPlayers = 0
        private set

    /** Where a stream last stopped, by address (`mse:<id>` or the URL): close → reopen resumes there. */
    private val lastPositions = ConcurrentHashMap<String, Double>()

    /** What the player may ask of the page that owns the media. */
    interface PageBridge {
        fun cookieHeader(url: String): String?
        fun runScript(script: String)

        /** Synchronous script evaluation (used for blob: materialization and seek state). */
        fun evalJs(script: String): String? = null
    }

    /** Entry point from a media tap. */
    private val blobExecutor = java.util.concurrent.Executors.newSingleThreadExecutor { r ->
        Thread(r, "nirvana-blob-mse").apply { isDaemon = true }
    }

    fun show(activity: Activity, mediaUrl: String, pageUrl: String?, info: String?, page: PageBridge?) {
        when {
            mediaUrl.startsWith("mse:") -> {
                val id = mediaUrl.substringAfter("mse:").toLongOrNull()
                if (id == null || MseBridge.nativeInfo(id) == null) {
                    toast(activity, "This media is no longer on the page")
                    return
                }
                PlayerSession(activity, pageUrl, info, page).openMse(id)
            }
            mediaUrl.startsWith("blob:") -> {
                val bridge = page
                if (bridge == null) {
                    toast(activity, "This site's media can't be played here yet")
                    return
                }
                // Materialize large page blobs off the UI main thread so playback setup never freezes UI.
                blobExecutor.execute {
                    val id = runCatching { materializeBlob(bridge, mediaUrl, info) }.getOrNull()
                    activity.runOnUiThread {
                        if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                        if (id == null) {
                            toast(activity, "This site's media can't be played here yet")
                        } else {
                            PlayerSession(activity, pageUrl, info, page).openMse(id)
                        }
                    }
                }
            }
            else -> PlayerSession(activity, pageUrl, info, page).openProgressive(mediaUrl)
        }
    }

    fun show(activity: Activity, mediaUrl: String, pageUrl: String?) {
        show(activity, mediaUrl, pageUrl, null, null)
    }

    private fun toast(activity: Activity, text: String) {
        android.widget.Toast.makeText(activity, text, android.widget.Toast.LENGTH_SHORT).show()
    }

    /**
     * Copies a page blob (`__nirvanaBlobFor`) into the engine's MSE store in 2 MiB
     * chunks and returns the new source id, or null when the page has no such blob.
     */
    internal fun materializeBlob(page: PageBridge, blobUrl: String, info: String?): Long? {
        val escaped = JSONObject.quote(blobUrl)
        val audioHint = info?.let { runCatching { JSONObject(it).optString("tag") }.getOrNull() } == "audio"
        val fallback = if (audioHint) "audio/mpeg" else "video/mp4"
        val script = """
            (function () {
              var b = __nirvanaBlobFor($escaped);
              if (!b) return 'no-blob';
              var u8 = b._u8;
              if (!u8 || !u8.length) return 'empty';
              var mime = String(b.type || '').toLowerCase();
              if (!/^(video|audio)\//.test(mime)) {
                mime = /\.webm(\?|$)/.test(b.name || '') ? 'video/webm'
                  : /\.mp3(\?|$)/.test(b.name || '') ? 'audio/mpeg'
                  : /\.m4a(\?|$)/.test(b.name || '') ? 'audio/mp4'
                  : '$fallback';
              }
              var id = __nirvanaMseCreate();
              __nirvanaMseAddTrack(id, mime);
              var CH = 2097152;
              for (var off = 0; off < u8.length; off += CH) {
                __nirvanaMseAppend(id, 0, u8.subarray(off, Math.min(off + CH, u8.length)), 0);
              }
              __nirvanaMseEnd(id);
              return String(id);
            })()
        """.trimIndent()
        return page.evalJs(script)?.trim()?.toLongOrNull()
    }

    /**
     * One full-screen player. Owns the ExoPlayer, its sources, the page's 250 ms clock
     * report, the double-tap seek and the landscape auto-rotate.
     */
    @OptIn(UnstableApi::class)
    private class PlayerSession(
        private val activity: Activity,
        private val pageUrl: String?,
        private val info: String?,
        private val page: PageBridge?,
    ) {
        private val dialog = Dialog(activity, android.R.style.Theme_Black_NoTitleBar_Fullscreen)
        private val video = PlayerView(activity).apply {
            setShowBuffering(PlayerView.SHOW_BUFFERING_NEVER)
            setKeepContentOnPlayerReset(true)
            setShowSubtitleButton(true)
            setShowFastForwardButton(true)
            setShowRewindButton(true)
            useController = true
        }
        private val spinner = ProgressBar(activity).apply {
            isIndeterminate = true
            indeterminateTintList = android.content.res.ColorStateList.valueOf(BrowserTheme.accent(BrowserTheme.accentKeyFor(activity)).dark)
        }
        private var errorPanel: LinearLayout? = null
        private var errorDetailView: TextView? = null
        private var player: ExoPlayer? = null
        private val handler = android.os.Handler(activity.mainLooper)

        // --- address & playback state
        private var isMse = false
        private var mseId = 0L
        private var mediaUrl = ""
        private var fallbackSources: List<Pair<String, String>> = emptyList()
        private var fallbackIndex = 0
        private var retriedWithoutReferer = false
        private var sourceStartSec = 0.0
        private var clipDurationSec = 0.0
        private var storeEnded = false
        private var rebuilding = false
        private var consecutiveErrors = 0
        private var fellBackToVideoOnly = false
        private var previousOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        private var rotatedForVideo = false
        private var speedIndex = 2 // 1.0x
        private val speeds = floatArrayOf(0.5f, 0.75f, 1.0f, 1.25f, 1.5f, 2.0f)
        private var resizeModeIndex = 0
        private val resizeModes = intArrayOf(
            AspectRatioFrameLayout.RESIZE_MODE_FIT,
            AspectRatioFrameLayout.RESIZE_MODE_ZOOM,
            AspectRatioFrameLayout.RESIZE_MODE_FILL,
        )

        /** Audio-only media (`<audio>`): the dialog stays as opened, no auto-rotate. */
        private var audioOnly = false

        fun openProgressive(url: String) {
            mediaUrl = url
            audioOnly = info?.let { runCatching { JSONObject(it).optString("tag") }.getOrNull() } == "audio"
            fallbackSources = parseFallbackSources(info, url)
            fallbackIndex = 0
            retriedWithoutReferer = false
            buildUi(mediaUrl)
            val firstMime = fallbackSources.firstOrNull()?.second
            start(buildProgressiveSource(url, firstMime, sendReferer = true), url)
        }

        fun openMse(id: Long) {
            isMse = true
            mseId = id
            mediaUrl = "mse:$id"
            audioOnly = info?.let { runCatching { JSONObject(it).optString("tag") }.getOrNull() } == "audio"
            val data = parseMseInfo(id) ?: run {
                dismiss()
                toast(activity, "This media is no longer on the page")
                return
            }
            if (data.tracks.isEmpty()) {
                dismiss()
                toast(activity, "The page hasn't sent any media yet")
                return
            }
            buildUi(mediaUrl)
            // Start where the page's element is (a site often pre-seeks), else where we
            // last stopped, else at the beginning.
            val pageAt = pageElementTime(id)
            val resumeAt = lastPositions[mediaUrl] ?: 0.0
            val startAt = when {
                pageAt > 1.0 -> pageAt
                resumeAt > 1.0 -> resumeAt
                else -> 0.0
            }
            if (data.duration > 0.0) clipDurationSec = data.duration
            sourceStartSec = startAt
            start(buildMseSource(startAt), mediaUrl)
        }

        // ------------------------------------------------------------------ sources

        private fun buildProgressiveSource(url: String, mimeHint: String? = null, sendReferer: Boolean = true): MediaSource {
            val http = httpFactory(url, sendReferer)
            val data = DefaultDataSource.Factory(activity, http)
            val factory = DefaultMediaSourceFactory(activity).setDataSourceFactory(MseOrHttpDataSource.Factory(data))
            return factory.createMediaSource(progressiveItem(url, mimeHint))
        }

        private fun buildMseSource(startSec: Double, videoOnly: Boolean = false): MediaSource {
            val http = httpFactory(pageUrl ?: mediaUrl)
            val sourceFactory = DefaultMediaSourceFactory(activity)
                .setDataSourceFactory(MseOrHttpDataSource.Factory(http))
            val info = parseMseInfo(mseId)
            val videoTrack = info?.tracks?.firstOrNull { it.mime.startsWith("video/") }
            val audioTracks = info?.tracks.orEmpty().filter { it.mime.startsWith("audio/") }
            // Track merges can be rejected when the video and audio windows differ
            // (unequal buffered ends); after repeated errors the video track goes alone.
            val tracks = when {
                videoOnly && videoTrack != null -> listOf(videoTrack)
                videoTrack != null -> listOfNotNull(videoTrack) + audioTracks
                else -> audioTracks
            }
            val sources = tracks.map { tr ->
                val item = MediaItem.Builder()
                    .setUri(MseBridge.uri(mseId, tr.index, startSec))
                    .setMimeType(tr.mime.substringBefore(';').trim())
                    .build()
                sourceFactory.createMediaSource(item)
            }
            if (sources.isEmpty()) {
                // Nothing playable yet; open() waits for the page to append.
                val anyTrack = info?.tracks?.firstOrNull()
                val item = MediaItem.Builder()
                    .setUri(MseBridge.uri(mseId, anyTrack?.index ?: 0, startSec))
                    .build()
                return sourceFactory.createMediaSource(item)
            }
            val base: MediaSource = if (sources.size == 1) {
                sources[0]
            } else {
                MergingMediaSource(*sources.toTypedArray())
            }
            // Bound the timeline to the stream's duration when the page declared one (or
            // pinned it at endOfStream): the seekbar and the clock mean real media time.
            val duration = info?.duration?.takeIf { d -> d > 0.0 } ?: 0.0
            clipDurationSec = maxOf(clipDurationSec, duration)
            return if (clipDurationSec > 0.0) {
                ClippingMediaSource.Builder(base)
                    .setEndPositionUs((clipDurationSec * 1_000_000).toLong())
                    .build()
            } else {
                base
            }
        }

        /** Rebuilds the MSE stream from [startSec] (a seek, a quality switch, a retry). */
        private fun rebuildAt(startSec: Double, notifyPageSeek: Boolean = false) {
            if (rebuilding || !isMse) return
            rebuilding = true
            try {
                val p = player ?: return
                MseBridge.pendingSwitch.remove(mseId)
                if (notifyPageSeek) {
                    page?.runScript("typeof __nirvanaMediaSeek==='function'&&__nirvanaMediaSeek($mseId,$startSec)")
                }
                sourceStartSec = startSec
                lastPositions[mediaUrl] = startSec
                p.setMediaSource(buildMseSource(startSec, videoOnly = fellBackToVideoOnly))
                p.prepare()
                p.play()
            } catch (e: Exception) {
                showError(e.message)
            }
            rebuilding = false
        }

        private fun httpFactory(url: String, sendReferer: Boolean = true): DefaultHttpDataSource.Factory {
            val headers = buildMap {
                if (sendReferer && !pageUrl.isNullOrBlank()) {
                    put("Referer", pageUrl)
                    runCatching {
                        val u = java.net.URI(pageUrl)
                        if (!u.scheme.isNullOrBlank() && !u.host.isNullOrBlank()) {
                            val port = if (u.port > 0) ":${u.port}" else ""
                            put("Origin", "${u.scheme}://${u.host}$port")
                        }
                    }
                }
                page?.cookieHeader(url)?.takeIf { it.isNotBlank() }?.let { put("Cookie", it) }
            }
            return DefaultHttpDataSource.Factory()
                .setUserAgent(UA)
                .setConnectTimeoutMs(12_000)
                .setReadTimeoutMs(25_000)
                .setAllowCrossProtocolRedirects(true)
                .setDefaultRequestProperties(headers)
        }

        private fun resolveRelativeUrl(raw: String): String {
            val trimmed = raw.trim()
            if (trimmed.startsWith("http://") || trimmed.startsWith("https://") ||
                trimmed.startsWith("data:") || trimmed.startsWith("content:") || trimmed.startsWith("file:")) {
                return trimmed
            }
            if (trimmed.startsWith("//")) return "https:$trimmed"
            val base = pageUrl?.takeIf { it.isNotBlank() } ?: return trimmed
            return runCatching { java.net.URI(base).resolve(trimmed).toString() }.getOrDefault(trimmed)
        }

        private fun parseFallbackSources(info: String?, primaryUrl: String): List<Pair<String, String>> {
            val out = ArrayList<Pair<String, String>>()
            val seen = HashSet<String>()
            if (!info.isNullOrBlank()) {
                val obj = runCatching { JSONObject(info) }.getOrNull()
                val arr = obj?.optJSONArray("sources")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val s = arr.optJSONObject(i) ?: continue
                        val raw = s.optString("src").trim()
                        if (raw.isBlank() || raw.startsWith("blob:") || raw.startsWith("mse:")) continue
                        val resolved = resolveRelativeUrl(raw)
                        if (seen.add(resolved)) {
                            out.add(resolved to s.optString("type").trim())
                        }
                    }
                }
            }
            if (seen.add(primaryUrl)) {
                out.add(0, primaryUrl to "")
            }
            return out
        }

        /** A media item with a MIME hint for adaptive streams and the page's `<track>` subtitles. */
        private fun progressiveItem(url: String, mimeHint: String? = null): MediaItem {
            val path = url.toUri().path?.lowercase() ?: ""
            val hint = mimeHint?.substringBefore(';')?.trim()?.lowercase().orEmpty()
            val mime = when {
                hint.contains("mpegurl") || path.endsWith(".m3u8") || url.contains(".m3u8", ignoreCase = true) -> MimeTypes.APPLICATION_M3U8
                hint == "application/dash+xml" || path.endsWith(".mpd") || url.contains(".mpd", ignoreCase = true) -> MimeTypes.APPLICATION_MPD
                hint.contains("ms-sstr") || path.endsWith(".ism") || path.endsWith("/manifest") -> MimeTypes.APPLICATION_SS
                hint.isNotEmpty() -> hint
                else -> null
            }
            return MediaItem.Builder().setUri(url).apply {
                if (mime != null) setMimeType(mime)
                val subs = parseSubtitleConfigs(info)
                if (subs.isNotEmpty()) setSubtitleConfigurations(subs)
            }.build()
        }

        /** The page's `<track>` elements as side-loaded WebVTT/SRT/TTML subtitles. */
        private fun parseSubtitleConfigs(info: String?): List<MediaItem.SubtitleConfiguration> {
            if (info.isNullOrBlank()) return emptyList()
            val obj = runCatching { JSONObject(info) }.getOrNull() ?: return emptyList()
            val tracks = runCatching { obj.optJSONArray("tracks") }.getOrNull() ?: return emptyList()
            return buildList {
                for (i in 0 until tracks.length()) {
                    val t = runCatching { tracks.optJSONObject(i) }.getOrNull() ?: continue
                    val raw = t.optString("src").trim()
                    if (raw.isBlank()) continue
                    val src = resolveRelativeUrl(raw)
                    if (!src.startsWith("http") && !src.startsWith("data:")) continue
                    val low = src.lowercase()
                    val subMime = when {
                        low.contains(".srt") -> MimeTypes.APPLICATION_SUBRIP
                        low.contains(".ttml") || low.contains(".xml") -> MimeTypes.APPLICATION_TTML
                        else -> MimeTypes.TEXT_VTT
                    }
                    add(MediaItem.SubtitleConfiguration.Builder(src.toUri())
                        .setMimeType(subMime)
                        .setLanguage(t.optString("lang").ifBlank { null })
                        .setLabel(t.optString("label").ifBlank { null })
                        .setSelectionFlags(if (t.optBoolean("default")) C.SELECTION_FLAG_DEFAULT else 0)
                        .build())
                }
            }
        }

        // ------------------------------------------------------------------ MSE store reads

        private data class MseTrack(val index: Int, val mime: String, val ranges: List<Pair<Double, Double>>)

        private data class MseInfo(val tracks: List<MseTrack>, val duration: Double, val ended: Boolean)

        private fun parseMseInfo(id: Long): MseInfo? {
            val json = MseBridge.nativeInfo(id) ?: return null
            return runCatching {
                val obj = JSONObject(json)
                val arr = obj.optJSONArray("tracks") ?: return@runCatching MseInfo(emptyList(), 0.0, false)
                val tracks = buildList {
                    for (i in 0 until arr.length()) {
                        val t = arr.optJSONObject(i) ?: continue
                        val rangesArr = t.optJSONArray("ranges") ?: continue
                        val ranges = buildList {
                            for (r in 0 until rangesArr.length()) {
                                val pair = rangesArr.optJSONArray(r) ?: continue
                                add(pair.optDouble(0) to pair.optDouble(1))
                            }
                        }
                        add(MseTrack(i, t.optString("mime"), ranges))
                    }
                }
                MseInfo(tracks, obj.optDouble("duration", -1.0).takeIf { d -> !d.isNaN() } ?: -1.0, obj.optBoolean("ended"))
            }.getOrNull()
        }

        /** The page element's currentTime for a MediaSource id, or 0. */
        private fun pageElementTime(id: Long): Double {
            val script = """
                (function () {
                  var all = document.querySelectorAll('video,audio');
                  for (var i = 0; i < all.length; i++) {
                    if (all[i].getAttribute('data-nirvana-mse') === '$id') return String(all[i].currentTime || 0);
                  }
                  return '0';
                })()
            """.trimIndent()
            return page?.evalJs(script)?.trim()?.toDoubleOrNull() ?: 0.0
        }

        // ------------------------------------------------------------------ player + UI

        private fun start(source: MediaSource, address: String) {
            val renderers = DefaultRenderersFactory(activity)
                .setExtensionRendererMode(DefaultRenderersFactory.EXTENSION_RENDERER_MODE_ON)
                .setEnableDecoderFallback(true)
            val p = ExoPlayer.Builder(activity, renderers).build()
            player = p
            p.setAudioAttributes(
                AudioAttributes.Builder().setContentType(C.AUDIO_CONTENT_TYPE_MOVIE).setUsage(C.USAGE_MEDIA).build(),
                /* handleAudioFocus = */ true,
            )
            video.player = p
            p.setMediaSource(source)
            p.addListener(object : Player.Listener {
                override fun onPlaybackStateChanged(state: Int) {
                    spinner.visibility = if (state == Player.STATE_BUFFERING) View.VISIBLE else View.GONE
                    if (state == Player.STATE_READY) {
                        consecutiveErrors = 0
                    }
                    if (state == Player.STATE_ENDED) {
                        if (isMse) {
                            val switch = MseBridge.pendingSwitch.remove(mseId)
                            if (switch != null && !switch.isNaN()) {
                                // An adaptive quality change: continue at the new init segment.
                                rebuildAt(switch)
                                return
                            }
                        }
                        reportTick(ended = true)
                        lastPositions.remove(address)
                    }
                }

                override fun onPlayerError(e: PlaybackException) {
                    if (isMse) {
                        consecutiveErrors += 1
                        // Repeated failures usually mean the video and audio windows
                        // don't align for MergingMediaSource: drop to video only.
                        if (consecutiveErrors == 2 && !fellBackToVideoOnly &&
                            parseMseInfo(mseId)?.tracks?.any { it.mime.startsWith("video/") } == true) {
                            fellBackToVideoOnly = true
                            rebuildAt((p.currentPosition / 1000.0).coerceAtLeast(0.0), notifyPageSeek = true)
                            return
                        }
                        // The stream ran out behind us (the page evicted it, or a seek
                        // landed outside what's buffered): reopen from where we are.
                        val at = (p.currentPosition / 1000.0).coerceAtLeast(0.0)
                        val data = parseMseInfo(mseId)
                        val canResume = data != null &&
                            !data.ended &&
                            consecutiveErrors <= 3 &&
                            (clipDurationSec <= 0.0 || at < clipDurationSec - 1.0)
                        if (canResume) {
                            rebuildAt(at, notifyPageSeek = true)
                            return
                        }
                    } else {
                        // Some CDNs reject cross-origin Referer/Origin headers with 403.
                        if (!retriedWithoutReferer) {
                            retriedWithoutReferer = true
                            val cur = fallbackSources.getOrNull(fallbackIndex)
                            p.setMediaSource(buildProgressiveSource(cur?.first ?: mediaUrl, cur?.second, sendReferer = false))
                            p.prepare()
                            p.play()
                            return
                        }
                        // Try alternate <source> URLs declared on the <video> element.
                        if (fallbackIndex + 1 < fallbackSources.size) {
                            fallbackIndex += 1
                            retriedWithoutReferer = false
                            val next = fallbackSources[fallbackIndex]
                            mediaUrl = next.first
                            p.setMediaSource(buildProgressiveSource(next.first, next.second, sendReferer = true))
                            p.prepare()
                            p.play()
                            return
                        }
                    }
                    showError(e.errorCodeName)
                }

                override fun onVideoSizeChanged(videoSize: androidx.media3.common.VideoSize) {
                    if (audioOnly || rotatedForVideo) return
                    if (videoSize.width > 0 && videoSize.height > 0 && videoSize.width > videoSize.height * 1.2f) {
                        previousOrientation = activity.requestedOrientation
                        activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                        rotatedForVideo = true
                    }
                }
            })
            p.playWhenReady = true
            p.prepare()
            startTicker()

            dialog.setContentView(dialogRoot)
            dialog.window?.apply {
                setBackgroundDrawable(Color.BLACK.toDrawable())
                addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
                WindowCompat.setDecorFitsSystemWindows(this, false)
                WindowInsetsControllerCompat(this, decorView).apply {
                    hide(WindowInsetsCompat.Type.systemBars())
                    systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                }
            }
            dialog.setOnDismissListener {
                openPlayers = (openPlayers - 1).coerceAtLeast(0)
                stopTicker()
                if (rotatedForVideo) {
                    activity.requestedOrientation = previousOrientation
                    rotatedForVideo = false
                }
                player?.release()
                player = null
            }
            openPlayers += 1
            dialog.show()
        }

        private lateinit var dialogRoot: FrameLayout

        // The double-tap listener returns false, so every touch still reaches PlayerView,
        // which handles its own clicks and accessibility; lint can't see through that.
        @SuppressLint("ClickableViewAccessibility")
        private fun buildUi(address: String) {
            val root = FrameLayout(activity).apply { setBackgroundColor(Color.BLACK) }
            dialogRoot = root
            root.addView(video, FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER
            ))

            root.addView(spinner, FrameLayout.LayoutParams(Ui.dp(activity, 40), Ui.dp(activity, 40), Gravity.CENTER))

            // The seek bar in Nirvana's colours: accent for what's played, a soft white for
            // what's loaded, and a white scrubber.
            video.findViewById<androidx.media3.ui.DefaultTimeBar>(androidx.media3.ui.R.id.exo_progress)?.apply {
                setPlayedColor(BrowserTheme.accent(BrowserTheme.accentKeyFor(activity)).dark)
                setScrubberColor(Color.WHITE)
                setBufferedColor(0x66FFFFFF)
                setUnplayedColor(0x33FFFFFF)
            }

            // Double-tap anywhere: the left third rewinds 10 s, the right third skips
            // 10 s; a plain tap still reaches PlayerView's own controls.
            // A bubble on the tapped side says how far the double-tap moved (taps in a row add up).
            val rewindBubble = seekBubble()
            val forwardBubble = seekBubble()
            root.addView(rewindBubble, FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_VERTICAL or Gravity.START
            ).apply { marginStart = Ui.dp(activity, 40) })
            root.addView(forwardBubble, FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_VERTICAL or Gravity.END
            ).apply { marginEnd = Ui.dp(activity, 40) })
            val taps = GestureDetector(activity, object : GestureDetector.SimpleOnGestureListener() {
                override fun onDoubleTap(e: MotionEvent): Boolean {
                    val back = e.x < root.width / 3f
                    seekBy(if (back) -10_000L else 10_000L)
                    showSeekBubble(if (back) rewindBubble else forwardBubble, back)
                    return true
                }
            })
            video.setOnTouchListener { _, event ->
                taps.onTouchEvent(event)
                false
            }

            // Error state, shown when the platform player can't open the media.
            val error = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER_HORIZONTAL
                visibility = View.GONE
                setPadding(Ui.dp(activity, 32), 0, Ui.dp(activity, 32), 0)
            }
            errorPanel = error
            error.addView(TextView(activity).apply {
                Type.apply(this, TextRole.HEADLINE)
                setTextColor(Color.WHITE)
                gravity = Gravity.CENTER
                text = activity.getString(R.string.video_error_title)
            })
            val detail = TextView(activity).apply {
                Type.apply(this, TextRole.SUPPORTING)
                setTextColor(0xB3FFFFFF.toInt())
                gravity = Gravity.CENTER
                text = activity.getString(R.string.video_error_detail)
                setPadding(0, Ui.dp(activity, 6), 0, Ui.dp(activity, 18))
            }
            errorDetailView = detail
            error.addView(detail)
            val actions = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER
            }
            actions.addView(TextView(activity).apply {
                Type.apply(this, TextRole.LABEL)
                setTextColor(Color.WHITE)
                text = activity.getString(R.string.video_retry)
                gravity = Gravity.CENTER
                setPadding(Ui.dp(activity, 20), Ui.dp(activity, 12), Ui.dp(activity, 20), Ui.dp(activity, 12))
                background = Ui.rounded(0x33FFFFFF, Ui.dp(activity, 22).toFloat())
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT
                ).apply { rightMargin = Ui.dp(activity, 10) }
                setOnClickListener {
                    error.visibility = View.GONE
                    video.visibility = View.VISIBLE
                    spinner.visibility = View.VISIBLE
                    consecutiveErrors = 0
                    retriedWithoutReferer = false
                    fallbackIndex = 0
                    if (isMse) {
                        rebuildAt(sourceStartSec, notifyPageSeek = true)
                    } else {
                        player?.apply {
                            setMediaSource(buildProgressiveSource(mediaUrl, sendReferer = true))
                            prepare()
                            play()
                        }
                    }
                }
            })
            actions.addView(TextView(activity).apply {
                Type.apply(this, TextRole.LABEL)
                setTextColor(Color.BLACK)
                text = activity.getString(R.string.video_open_external)
                gravity = Gravity.CENTER
                setPadding(Ui.dp(activity, 20), Ui.dp(activity, 12), Ui.dp(activity, 20), Ui.dp(activity, 12))
                background = Ui.rounded(Color.WHITE, Ui.dp(activity, 22).toFloat())
                setOnClickListener {
                    openExternally(activity, address)
                    dialog.dismiss()
                }
            })
            error.addView(actions)
            root.addView(error, FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER
            ))

            // Top bar: close, title/host, speed, resize mode, and quality/tracks picker, over a
            // dark fade so it reads on bright video, and shown and hidden with the controls.
            val bar = LinearLayout(activity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPadding(Ui.dp(activity, 8), Ui.dp(activity, 12), Ui.dp(activity, 12), Ui.dp(activity, 28))
                background = android.graphics.drawable.GradientDrawable(
                    android.graphics.drawable.GradientDrawable.Orientation.TOP_BOTTOM,
                    intArrayOf(0xB3000000.toInt(), 0x59000000, 0x00000000)
                )
            }
            video.setControllerVisibilityListener(PlayerView.ControllerVisibilityListener { visibility ->
                val show = visibility == View.VISIBLE
                bar.animate().cancel()
                if (show) {
                    bar.visibility = View.VISIBLE
                    bar.animate().alpha(1f).setDuration(180).start()
                } else {
                    bar.animate().alpha(0f).setDuration(220).withEndAction { bar.visibility = View.GONE }.start()
                }
            })
            bar.addView(ImageView(activity).apply {
                setImageDrawable(ContextCompat.getDrawable(activity, R.drawable.ic_close))
                setColorFilter(Color.WHITE)
                contentDescription = "Close player"
                val pad = Ui.dp(activity, 10)
                setPadding(pad, pad, pad, pad)
                background = Ui.rounded(0x33FFFFFF, Ui.dp(activity, 22).toFloat())
                layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 44), Ui.dp(activity, 44))
                setOnClickListener { dialog.dismiss() }
            })
            val titleText = info?.let { runCatching { JSONObject(it).optString("title") }.getOrNull() }
                ?.takeIf { it.isNotBlank() }
                ?: SiteIcons.hostOf(pageUrl ?: address)
                ?: ""
            bar.addView(TextView(activity).apply {
                Type.apply(this, TextRole.LABEL)
                setTextColor(0xE6FFFFFF.toInt())
                text = titleText
                maxLines = 1
                ellipsize = android.text.TextUtils.TruncateAt.END
                layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
                setPadding(Ui.dp(activity, 12), 0, Ui.dp(activity, 8), 0)
            })
            fun pillButton(label: String, onClick: (TextView) -> Unit): TextView = TextView(activity).apply {
                Type.apply(this, TextRole.LABEL)
                setTextColor(Color.WHITE)
                text = label
                gravity = Gravity.CENTER
                setPadding(Ui.dp(activity, 12), Ui.dp(activity, 7), Ui.dp(activity, 12), Ui.dp(activity, 7))
                background = Ui.rounded(0x33FFFFFF, Ui.dp(activity, 16).toFloat())
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT
                ).apply { leftMargin = Ui.dp(activity, 6) }
                setOnClickListener { onClick(this) }
            }
            bar.addView(pillButton("1x") { btn ->
                speedIndex = (speedIndex + 1) % speeds.size
                val sp = speeds[speedIndex]
                player?.playbackParameters = PlaybackParameters(sp)
                btn.text = if (sp == sp.toInt().toFloat()) "${sp.toInt()}x" else "${sp}x"
            })
            if (!audioOnly) {
                bar.addView(pillButton("Fit") { btn ->
                    resizeModeIndex = (resizeModeIndex + 1) % resizeModes.size
                    video.resizeMode = resizeModes[resizeModeIndex]
                    btn.text = when (resizeModeIndex) {
                        1 -> "Zoom"
                        2 -> "Fill"
                        else -> "Fit"
                    }
                })
            }
            bar.addView(pillButton("HD") { showTrackPicker() })
            root.addView(bar, FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP
            ))
        }

        private var seekRunMs = 0L
        private var seekRunBack = false

        /** The round label that flashes on the side of a double-tap seek. */
        private fun seekBubble(): TextView = TextView(activity).apply {
            Type.apply(this, TextRole.BODY_STRONG)
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            minWidth = Ui.dp(activity, 96)
            setPadding(Ui.dp(activity, 18), Ui.dp(activity, 14), Ui.dp(activity, 18), Ui.dp(activity, 14))
            background = Ui.rounded(0x66000000, Ui.dp(activity, 28).toFloat(), 0x33FFFFFF, Ui.dp(activity, 1))
            alpha = 0f
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        }

        private fun showSeekBubble(bubble: TextView, back: Boolean) {
            seekRunMs = if (bubble.alpha > 0f && seekRunBack == back) seekRunMs + 10_000L else 10_000L
            seekRunBack = back
            val secs = seekRunMs / 1000
            bubble.text = if (back) "\u00AB  $secs s" else "$secs s  \u00BB"
            bubble.animate().cancel()
            bubble.scaleX = 0.88f
            bubble.scaleY = 0.88f
            bubble.animate().alpha(1f).scaleX(1f).scaleY(1f).setStartDelay(0).setDuration(120).withEndAction {
                bubble.animate().alpha(0f).setStartDelay(520).setDuration(260).start()
            }.start()
        }

        private fun showTrackPicker() {
            val p = player ?: return
            val groups = p.currentTracks.groups
            val items = ArrayList<String>()
            val actions = ArrayList<() -> Unit>()
            items.add("Auto quality")
            actions.add {
                p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                    .clearOverridesOfType(C.TRACK_TYPE_VIDEO)
                    .build()
            }
            for (g in groups) {
                if (g.type == C.TRACK_TYPE_VIDEO) {
                    for (i in 0 until g.length) {
                        if (!g.isTrackSupported(i)) continue
                        val fmt = g.getTrackFormat(i)
                        val label = buildString {
                            if (fmt.height > 0) append("${fmt.height}p") else append("Video ${i + 1}")
                            if (fmt.bitrate > 0) append(" (${fmt.bitrate / 1000} kbps)")
                            if (g.isTrackSelected(i)) append(" ✓")
                        }
                        items.add(label)
                        actions.add {
                            p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                                .setOverrideForType(TrackSelectionOverride(g.mediaTrackGroup, i))
                                .build()
                        }
                    }
                }
            }
            if (items.size <= 1) {
                toast(activity, "Single quality stream")
                return
            }
            AlertDialog.Builder(activity)
                .setTitle("Video Quality")
                .setItems(items.toTypedArray()) { _, which -> actions.getOrNull(which)?.invoke() }
                .show()
        }

        private fun showError(detail: String? = null) {
            spinner.visibility = View.GONE
            video.visibility = View.INVISIBLE
            if (!detail.isNullOrBlank()) {
                errorDetailView?.text = activity.getString(R.string.video_error_failed, detail)
            }
            errorPanel?.visibility = View.VISIBLE
        }

        private fun seekBy(deltaMs: Long) {
            val p = player ?: return
            if (isMse) {
                val target = ((p.currentPosition + deltaMs) / 1000.0).coerceIn(0.0,
                    if (clipDurationSec > 0.0) clipDurationSec else Double.MAX_VALUE)
                rebuildAt(target, notifyPageSeek = true)
            } else {
                p.seekTo((p.currentPosition + deltaMs).coerceAtLeast(0))
            }
        }

        // ------------------------------------------------------------------ page clock

        /**
         * Reports the player's clock to the page every 250 ms (`__nirvanaMediaTick`):
         * the page's own player reads currentTime / timeupdate and keeps fetching
         * segments as it would inside a real browser.
         */
        private val tickRunnable = object : Runnable {
            override fun run() {
                val p = player ?: return
                val posSec = p.currentPosition / 1000.0
                val playing = p.isPlaying
                val ended = p.playbackState == Player.STATE_ENDED
                if (isMse) {
                    lastPositions[mediaUrl] = posSec
                    page?.runScript("__nirvanaMediaTick($mseId, $posSec, ${if (playing) 1 else 0}, ${if (ended) 1 else 0})")
                    // While the stream is live-growing, the store may have pinned a
                    // duration at endOfStream; report it so the page sees the final time.
                    if (!storeEnded && ended) {
                        storeEnded = true
                        parseMseInfo(mseId)?.duration?.takeIf { it > 0.0 }?.let { d ->
                            page?.runScript("__nirvanaMediaTick($mseId, ${posSec.coerceAtMost(d)}, 0, 1)")
                        }
                    }
                } else {
                    val src = JSONObject.quote(mediaUrl)
                    page?.runScript("__nirvanaMediaTick(-1, $posSec, ${if (playing) 1 else 0}, ${if (ended) 1 else 0}, $src)")
                }
                handler.postDelayed(this, 250)
            }
        }

        private fun startTicker() {
            handler.removeCallbacks(tickRunnable)
            handler.postDelayed(tickRunnable, 250)
        }

        private fun stopTicker() {
            handler.removeCallbacks(tickRunnable)
        }

        private fun reportTick(ended: Boolean) {
            val p = player ?: return
            val posSec = p.currentPosition / 1000.0
            if (isMse) {
                page?.runScript("__nirvanaMediaTick($mseId, $posSec, 0, ${if (ended) 1 else 0})")
            } else {
                val src = JSONObject.quote(mediaUrl)
                page?.runScript("__nirvanaMediaTick(-1, $posSec, 0, ${if (ended) 1 else 0}, $src)")
            }
        }

        fun dismiss() {
            dialog.dismiss()
        }
    }

    private fun openExternally(activity: Activity, mediaUrl: String) {
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(mediaUrl.toUri(), "video/*")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        try {
            activity.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            toast(activity, "No app on this phone can open this video")
        }
    }
}
