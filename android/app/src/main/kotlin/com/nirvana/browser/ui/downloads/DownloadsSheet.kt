package com.nirvana.browser.ui.downloads

import android.app.Activity
import android.app.DownloadManager
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.view.View
import android.widget.ImageView
import android.widget.LinearLayout
import com.nirvana.browser.R
import com.nirvana.browser.data.DownloadLog
import com.nirvana.browser.ui.icons.SiteIcons
import com.nirvana.browser.ui.kit.Ui
import com.nirvana.browser.ui.sheets.BrowserListsSheet
import com.nirvana.browser.ui.theme.BrowserPalette
import java.text.DateFormat
import java.util.Date

/**
 * The Downloads sheet: every file this app downloaded, newest first, with a coloured tile
 * for its kind, live progress while it is still coming in, and a tap to open it.
 */
object DownloadsSheet {

    /** Where a download stands, read from the download manager (or a saved file). */
    class Status(val done: Boolean, val failed: Boolean, val line: String, val uri: Uri?, val mime: String?)

    fun show(activity: Activity, p: BrowserPalette, log: DownloadLog, notice: (String) -> Unit) {
        val f = BrowserListsSheet.frame(activity, p, "Downloads", fullHeight = false)
        val manager = activity.getSystemService(DownloadManager::class.java)
        val handler = Handler(Looper.getMainLooper())
        var ticking = false

        fun render() {
            f.body.removeAllViews()
            val entries = log.entries()
            f.action.visibility = if (entries.isEmpty()) View.GONE else View.VISIBLE
            f.action.text = "Clear list"
            f.action.setOnClickListener {
                log.clear()
                render()
            }
            if (entries.isEmpty()) {
                f.body.addView(empty(activity, p))
                return
            }
            var anyRunning = false
            for (e in entries) {
                val st = status(manager, e)
                if (!st.done && !st.failed) anyRunning = true
                f.body.addView(row(activity, p, e, st, onOpen = {
                    when {
                        st.done && st.uri != null -> open(activity, st.uri, st.mime ?: e.mime, notice)
                        st.failed -> notice("Couldn't download ${e.name}")
                        st.done -> notice("${e.name} is in your Downloads folder")
                        else -> notice("${e.name} is still downloading")
                    }
                }, onRemove = {
                    log.remove(e)
                    render()
                }))
            }
            // Progress moves on its own while something is downloading.
            if (anyRunning && !ticking) {
                ticking = true
                handler.postDelayed({
                    ticking = false
                    if (f.dialog.isShowing) render()
                }, 800)
            }
        }

        render()
        f.dialog.setOnDismissListener { handler.removeCallbacksAndMessages(null) }
        f.dialog.show()
    }

    fun status(manager: DownloadManager?, e: DownloadLog.Entry): Status {
        val time = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(e.time))
        val host = SiteIcons.hostOf(e.sourceUrl)
        fun doneLine(size: Long) = listOfNotNull(
            DownloadLog.sizeLabel(size).ifEmpty { null }, host, time
        ).joinToString("  ·  ")
        if (e.managerId < 0) {
            val uri = e.contentUri.takeIf { it.isNotEmpty() }?.let { Uri.parse(it) }
            return Status(true, false, doneLine(e.size), uri, e.mime)
        }
        val m = manager ?: return Status(true, false, doneLine(e.size), null, e.mime)
        return try {
            m.query(DownloadManager.Query().setFilterById(e.managerId))?.use { c ->
                if (!c.moveToFirst()) return Status(false, true, "Removed from Downloads", null, null)
                val state = c.getInt(c.getColumnIndexOrThrow(DownloadManager.COLUMN_STATUS))
                val got = c.getLong(c.getColumnIndexOrThrow(DownloadManager.COLUMN_BYTES_DOWNLOADED_SO_FAR))
                val total = c.getLong(c.getColumnIndexOrThrow(DownloadManager.COLUMN_TOTAL_SIZE_BYTES))
                when (state) {
                    DownloadManager.STATUS_SUCCESSFUL -> Status(
                        true, false, doneLine(if (total > 0) total else got),
                        m.getUriForDownloadedFile(e.managerId), m.getMimeTypeForDownloadedFile(e.managerId)
                    )
                    DownloadManager.STATUS_FAILED -> Status(false, true, "Download failed", null, null)
                    DownloadManager.STATUS_PAUSED -> Status(false, false, "Paused, waiting for the network", null, null)
                    DownloadManager.STATUS_PENDING -> Status(false, false, "Waiting to start", null, null)
                    else -> {
                        val line = if (total > 0) {
                            "${(got * 100 / total).coerceIn(0, 100)}%  ·  ${DownloadLog.sizeLabel(got)} of ${DownloadLog.sizeLabel(total)}"
                        } else {
                            "Downloading  ·  ${DownloadLog.sizeLabel(got)}"
                        }
                        Status(false, false, line, null, null)
                    }
                }
            } ?: Status(false, true, "Removed from Downloads", null, null)
        } catch (_: RuntimeException) {
            Status(true, false, doneLine(e.size), null, e.mime)
        }
    }

    private fun open(activity: Activity, uri: Uri, mime: String, notice: (String) -> Unit) {
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, mime.ifEmpty { "*/*" })
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        try {
            activity.startActivity(intent)
        } catch (_: ActivityNotFoundException) {
            notice("No app on this phone opens this kind of file")
        } catch (_: SecurityException) {
            notice("Couldn't open the file")
        }
    }

    private fun iconFor(kind: DownloadLog.Kind): Pair<Int, Int> = when (kind) {
        DownloadLog.Kind.IMAGE -> R.drawable.ic_image to Ui.Wells.PINK
        DownloadLog.Kind.VIDEO -> R.drawable.ic_video to Ui.Wells.RED
        DownloadLog.Kind.AUDIO -> R.drawable.ic_music to Ui.Wells.VIOLET
        DownloadLog.Kind.PDF -> R.drawable.ic_file_text to Ui.Wells.ORANGE
        DownloadLog.Kind.APP -> R.drawable.ic_package to Ui.Wells.GREEN
        DownloadLog.Kind.ARCHIVE -> R.drawable.ic_archive to Ui.Wells.SLATE
        DownloadLog.Kind.DOCUMENT -> R.drawable.ic_file_text to Ui.Wells.BLUE
        DownloadLog.Kind.OTHER -> R.drawable.ic_file to Ui.Wells.INDIGO
    }

    private fun row(
        activity: Activity,
        p: BrowserPalette,
        e: DownloadLog.Entry,
        st: Status,
        onOpen: () -> Unit,
        onRemove: () -> Unit
    ): View {
        val (icon, well) = iconFor(DownloadLog.kindOf(e.name, e.mime))
        val remove = ImageView(activity).apply {
            setImageResource(R.drawable.ic_close)
            setColorFilter(p.secondaryText)
            val pad = Ui.dp(activity, 11)
            setPadding(pad, pad, pad, pad)
            layoutParams = LinearLayout.LayoutParams(Ui.dp(activity, 40), Ui.dp(activity, 40))
            background = Ui.ripple(p, null, Ui.dp(activity, 20).toFloat())
            contentDescription = "Remove ${e.name} from the list"
            setOnClickListener { onRemove() }
        }
        val row = Ui.row(
            activity, p, icon, e.name, st.line, remove,
            iconWell = if (st.failed) p.dangerColor else well, onClick = onOpen
        )
        row.setPadding(Ui.dp(activity, 16), Ui.dp(activity, 8), Ui.dp(activity, 6), Ui.dp(activity, 8))
        if (!st.done && !st.failed) row.alpha = 0.85f
        return row
    }

    private fun empty(activity: Activity, p: BrowserPalette): View =
        BrowserListsSheet.emptyState(activity, p, R.drawable.ic_download, "No downloads yet",
            "Files you save from pages show up here, ready to open.")
}
