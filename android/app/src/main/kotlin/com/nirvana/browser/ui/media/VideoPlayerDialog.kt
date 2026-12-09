package com.nirvana.browser.ui.media

import android.app.Activity
import android.app.Dialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.net.Uri
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.core.content.ContextCompat
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.datasource.DefaultHttpDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.ui.PlayerView
import com.nirvana.browser.R
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.theme.TextRole
import com.nirvana.browser.ui.theme.Type

/**
 * Full-screen player for a page's `<video>`.
 *
 * The engine draws only a video's poster frame, so a tap hands the address to Media3
 * ExoPlayer: progressive files (MP4, WebM, MKV, MPEG-TS, FLV, Ogg, MP3, AAC, FLAC) and
 * adaptive streams (HLS `.m3u8`, DASH `.mpd`, SmoothStreaming) play here with the page's
 * address sent as the referrer, decoded by the phone's codecs. DRM-protected streams
 * (Widevine) are not supported. Anything the player can't open is offered to another app.
 */
object VideoPlayerDialog {

    private const val UA =
        "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36"

    /** What the player may ask of the page that owns the video. */
    interface PageBridge {
        fun cookieHeader(url: String): String?
        fun runScript(script: String)
    }

    /**
     * Entry point from a tap. `mse:<id>` addresses (Media Source Extensions) are not played
     * yet: the ExoPlayer side of MSE ([com.nirvana.browser.engine.MseDataSource]) is built
     * but not wired into this dialog.
     */
    fun show(activity: Activity, mediaUrl: String, pageUrl: String?, info: String?, page: PageBridge?) {
        if (mediaUrl.startsWith("mse:")) {
            android.widget.Toast.makeText(activity, "This site streams video in a way the player can't play yet", android.widget.Toast.LENGTH_SHORT).show()
            return
        }
        show(activity, mediaUrl, pageUrl)
    }

    fun show(activity: Activity, mediaUrl: String, pageUrl: String?) {
        val dialog = Dialog(activity, android.R.style.Theme_Black_NoTitleBar_Fullscreen)
        val root = FrameLayout(activity).apply { setBackgroundColor(Color.BLACK) }

        val video = PlayerView(activity).apply { setShowBuffering(PlayerView.SHOW_BUFFERING_NEVER) }
        root.addView(video, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER
        ))

        val spinner = ProgressBar(activity).apply {
            isIndeterminate = true
            indeterminateTintList = android.content.res.ColorStateList.valueOf(Color.WHITE)
        }
        root.addView(spinner, FrameLayout.LayoutParams(Ui.dp(activity, 40), Ui.dp(activity, 40), Gravity.CENTER))

        // Error state, shown when the platform player can't open the file.
        val error = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            visibility = View.GONE
            setPadding(Ui.dp(activity, 32), 0, Ui.dp(activity, 32), 0)
        }
        error.addView(TextView(activity).apply {
            Type.apply(this, TextRole.HEADLINE)
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            text = "This video can't be played here"
        })
        error.addView(TextView(activity).apply {
            Type.apply(this, TextRole.SUPPORTING)
            setTextColor(0xB3FFFFFF.toInt())
            gravity = Gravity.CENTER
            text = "The format or the site's protection isn't supported by the built-in player."
            setPadding(0, Ui.dp(activity, 6), 0, Ui.dp(activity, 18))
        })
        error.addView(TextView(activity).apply {
            Type.apply(this, TextRole.LABEL)
            setTextColor(Color.BLACK)
            text = "Open in another app"
            gravity = Gravity.CENTER
            setPadding(Ui.dp(activity, 20), Ui.dp(activity, 12), Ui.dp(activity, 20), Ui.dp(activity, 12))
            background = Ui.rounded(Color.WHITE, Ui.dp(activity, 22).toFloat())
            setOnClickListener {
                openExternally(activity, mediaUrl)
                dialog.dismiss()
            }
        })
        root.addView(error, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER
        ))

        // Top bar: close and the video's host.
        val bar = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(Ui.dp(activity, 8), Ui.dp(activity, 8), Ui.dp(activity, 16), Ui.dp(activity, 8))
        }
        bar.addView(ImageView(activity).apply {
            setImageDrawable(ContextCompat.getDrawable(activity, R.drawable.ic_close))
            setColorFilter(Color.WHITE)
            contentDescription = "Close video"
            val pad = Ui.dp(activity, 10)
            setPadding(pad, pad, pad, pad)
            background = Ui.rounded(0x33FFFFFF, Ui.dp(activity, 22).toFloat())
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 44), Ui.dp(activity, 44))
            setOnClickListener { dialog.dismiss() }
        })
        bar.addView(TextView(activity).apply {
            Type.apply(this, TextRole.LABEL)
            setTextColor(0xE6FFFFFF.toInt())
            text = SiteIcons.hostOf(pageUrl ?: mediaUrl) ?: ""
            maxLines = 1
            setPadding(Ui.dp(activity, 12), 0, 0, 0)
        })
        root.addView(bar, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP
        ))

        val headers = buildMap {
            if (!pageUrl.isNullOrBlank()) put("Referer", pageUrl)
        }
        val http = DefaultHttpDataSource.Factory()
            .setUserAgent(UA)
            .setAllowCrossProtocolRedirects(true)
            .setDefaultRequestProperties(headers)
        val player = ExoPlayer.Builder(activity)
            .setMediaSourceFactory(DefaultMediaSourceFactory(activity).setDataSourceFactory(http))
            .build()
        video.player = player
        player.setMediaItem(mediaItem(mediaUrl))
        player.addListener(object : Player.Listener {
            override fun onPlaybackStateChanged(state: Int) {
                spinner.visibility = if (state == Player.STATE_BUFFERING) View.VISIBLE else View.GONE
            }

            override fun onPlayerError(e: PlaybackException) {
                spinner.visibility = View.GONE
                video.visibility = View.INVISIBLE
                error.visibility = View.VISIBLE
            }
        })
        player.playWhenReady = true
        player.prepare()

        dialog.setContentView(root)
        dialog.window?.apply {
            setBackgroundDrawable(ColorDrawable(Color.BLACK))
            addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT)
        }
        dialog.setOnDismissListener { player.release() }
        dialog.show()
    }

    /** A media item with a MIME hint for adaptive streams whose address has no extension. */
    private fun mediaItem(url: String): MediaItem {
        val path = Uri.parse(url).path?.lowercase() ?: ""
        val mime = when {
            path.endsWith(".m3u8") || url.contains("m3u8", ignoreCase = true) -> MimeTypes.APPLICATION_M3U8
            path.endsWith(".mpd") || url.contains("/dash", ignoreCase = true) && url.contains(".mpd") -> MimeTypes.APPLICATION_MPD
            path.endsWith(".ism") || path.endsWith("/manifest") -> MimeTypes.APPLICATION_SS
            else -> null
        }
        return MediaItem.Builder().setUri(url).apply { if (mime != null) setMimeType(mime) }.build()
    }

    private fun openExternally(activity: Activity, mediaUrl: String) {
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(Uri.parse(mediaUrl), "video/*")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        try {
            activity.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            android.widget.Toast.makeText(activity, "No app on this phone can open this video", android.widget.Toast.LENGTH_SHORT).show()
        }
    }
}
