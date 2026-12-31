package com.nirvana.browser.engine

import android.net.Uri
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.util.UnstableApi
import androidx.media3.datasource.BaseDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.TransferListener
import java.io.EOFException
import java.io.IOException
import java.io.InterruptedIOException
import java.util.concurrent.ConcurrentHashMap
import androidx.core.net.toUri

// Trigger the shared native load in this file's class initializer.
@Suppress("unused")
private val nativeLibraryLoaded = NativeLibrary.ensure()

/**
 * Media Source Extensions: what a page appended to a `MediaSource` (fragmented MP4 or WebM
 * segments) lives in the engine's MSE store; the player reads it through these calls.
 */
object MseBridge {
    /** Source id -> start time (s) of a new init segment a reader reached (quality change). */
    val pendingSwitch = ConcurrentHashMap<Long, Double>()

    init {
        NativeLibrary.ensure()
    }

    @JvmStatic external fun nativeOpenReader(id: Long, track: Int, time: Double): Long
    @JvmStatic external fun nativeCloseReader(reader: Long)
    @JvmStatic external fun nativeRead(reader: Long, buf: ByteArray, off: Int, len: Int): Int
    @JvmStatic external fun nativeSwitchTime(): Double
    @JvmStatic external fun nativeInfo(id: Long): String?

    /** `mse://<id>/<track>?t=<seconds>` */
    fun uri(id: Long, track: Int, time: Double): Uri = "mse://$id/$track?t=$time".toUri()
}

/**
 * Streams one track of an MSE source as a single growing file: init segment, then media
 * fragments from the requested time. Waits (on the loader thread) while the page hasn't
 * appended the next fragment yet, and ends at the page's endOfStream() or at a switch to a
 * new init segment, which [MseBridge.pendingSwitch] reports to the player.
 */
@OptIn(UnstableApi::class)
class MseDataSource : BaseDataSource(false) {
    private var reader = -1L
    private var sourceId = 0L
    private var uri: Uri? = null
    private var opened = false

    override fun open(dataSpec: DataSpec): Long {
        transferInitializing(dataSpec)
        val u = dataSpec.uri
        uri = u
        sourceId = u.host?.toLongOrNull() ?: throw IOException("Bad MSE address $u")
        val track = u.pathSegments.firstOrNull()?.toIntOrNull() ?: 0
        val time = u.getQueryParameter("t")?.toDoubleOrNull() ?: 0.0
        val deadline = System.nanoTime() + 60_000_000_000L
        while (true) {
            reader = MseBridge.nativeOpenReader(sourceId, track, time)
            if (reader >= 0) break
            if (System.nanoTime() > deadline) throw IOException("The page appended no media")
            pause(40)
        }
        opened = true
        var skip = dataSpec.position
        if (skip > 0) {
            val tmp = ByteArray(16 * 1024)
            while (skip > 0) {
                val n = readInternal(tmp, 0, minOf(skip, tmp.size.toLong()).toInt())
                if (n == C.RESULT_END_OF_INPUT) throw EOFException()
                skip -= n
            }
        }
        transferStarted(dataSpec)
        return C.LENGTH_UNSET.toLong()
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
        if (length == 0) return 0
        val n = readInternal(buffer, offset, length)
        if (n > 0) bytesTransferred(n)
        return n
    }

    private fun readInternal(buffer: ByteArray, offset: Int, length: Int): Int {
        while (true) {
            val n = MseBridge.nativeRead(reader, buffer, offset, length)
            when {
                n > 0 -> return n
                n == -1 -> return C.RESULT_END_OF_INPUT
                n == -2 -> {
                    val t = MseBridge.nativeSwitchTime()
                    if (!t.isNaN()) MseBridge.pendingSwitch[sourceId] = t
                    return C.RESULT_END_OF_INPUT
                }
                else -> pause(15)
            }
        }
    }

    private fun pause(ms: Long) {
        try {
            Thread.sleep(ms)
        } catch (e: InterruptedException) {
            Thread.currentThread().interrupt()
            throw InterruptedIOException("MSE read cancelled")
        }
    }

    override fun getUri(): Uri? = uri

    override fun close() {
        if (reader >= 0) MseBridge.nativeCloseReader(reader)
        reader = -1
        uri = null
        if (opened) {
            opened = false
            transferEnded()
        }
    }

    class Factory : DataSource.Factory {
        override fun createDataSource(): DataSource = MseDataSource()
    }
}

/**
 * Routes by scheme: `mse://` streams come from the engine's MSE store, everything else
 * from the network (or the platform's data-scheme reader). This is what the player
 * hands to `DefaultMediaSourceFactory`, so one media item's tracks can mix both.
 */
@OptIn(UnstableApi::class)
class MseOrHttpDataSource(
    private val network: DataSource.Factory,
) : DataSource {
    private val listeners = ArrayList<TransferListener>()
    private var delegate: DataSource? = null

    override fun addTransferListener(transferListener: TransferListener) {
        listeners.add(transferListener)
    }

    override fun open(dataSpec: DataSpec): Long {
        val d = if (dataSpec.uri.scheme.equals("mse", ignoreCase = true)) {
            MseDataSource()
        } else {
            network.createDataSource()
        }
        for (l in listeners) d.addTransferListener(l)
        delegate = d
        return d.open(dataSpec)
    }

    override fun read(buffer: ByteArray, offset: Int, length: Int): Int =
        delegate?.read(buffer, offset, length) ?: C.RESULT_END_OF_INPUT

    override fun getUri(): Uri? = delegate?.uri

    override fun close() {
        val d = delegate
        delegate = null
        d?.close()
    }

    class Factory(private val network: DataSource.Factory) : DataSource.Factory {
        override fun createDataSource(): DataSource = MseOrHttpDataSource(network)
    }
}
