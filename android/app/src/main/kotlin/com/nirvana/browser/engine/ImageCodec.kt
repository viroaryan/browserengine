package com.nirvana.browser.engine

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.os.Build
import java.nio.ByteBuffer

/**
 * Android's image decoder, offered to the engine for formats its own codecs don't
 * handle (HEIC/HEIF, DNG and whatever the phone supports). The engine calls [decode] from
 * its worker threads after [install].
 */
object ImageCodec {
    @Volatile
    private var installed = false

    fun install() {
        if (installed) return
        NativeLibrary.ensure()
        if (!NativeLibrary.isLoaded) return
        nativeInstall()
        installed = true
    }

    /** Returns `[width, height, argb...]` (non-premultiplied), or null. */
    @JvmStatic
    fun decode(bytes: ByteArray, maxPixels: Int): IntArray? = try {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
        var sample = 1
        if (bounds.outWidth > 0 && bounds.outHeight > 0) {
            while (bounds.outWidth.toLong() / sample * (bounds.outHeight.toLong() / sample) > maxPixels) sample *= 2
        }
        val bitmap: Bitmap? = if (Build.VERSION.SDK_INT >= 28) {
            ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { decoder, info, _ ->
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                var s = 1
                while (info.size.width.toLong() / s * (info.size.height.toLong() / s) > maxPixels) s *= 2
                if (s > 1) decoder.setTargetSampleSize(s)
            }
        } else {
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
        }
        bitmap?.let { bmp ->
            val w = bmp.width
            val h = bmp.height
            val out = IntArray(2 + w * h)
            out[0] = w
            out[1] = h
            bmp.getPixels(out, 2, w, 0, 0, w, h)
            bmp.recycle()
            out
        }
    } catch (_: Throwable) {
        null
    }

    @JvmStatic
    private external fun nativeInstall()
}
