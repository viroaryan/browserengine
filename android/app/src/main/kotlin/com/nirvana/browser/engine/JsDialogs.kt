package com.nirvana.browser.engine

import android.app.Activity
import androidx.appcompat.app.AlertDialog
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import com.nirvana.browser.R
import java.lang.ref.WeakReference
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * The page's `alert`, `confirm` and `prompt`. The engine calls [show] from its own thread
 * and waits there for the answer while the dialog is on screen, so the page's script waits
 * too, as in every browser. Answers are `"<ok 0|1><block 0|1><text>"`; null means no
 * dialog could be shown (no activity, or called on the UI thread), and the page then sees
 * a dismissed dialog.
 */
object JsDialogs {
    private const val ALERT = 0
    private const val CONFIRM = 1
    private const val PROMPT = 2

    @Volatile
    private var installed = false

    @Volatile
    private var host: WeakReference<Activity>? = null

    fun install() {
        if (installed) return
        NativeLibrary.ensure()
        if (!NativeLibrary.isLoaded) return
        try {
            nativeInstall()
            installed = true
        } catch (_: UnsatisfiedLinkError) {
            // An older library without dialogs: pages see dismissed dialogs.
        }
    }

    /** The activity that shows page dialogs. */
    fun attach(activity: Activity) {
        host = WeakReference(activity)
    }

    fun detach(activity: Activity) {
        if (host?.get() === activity) host = null
    }

    @JvmStatic
    private external fun nativeInstall()

    @JvmStatic
    fun show(kind: Int, origin: String, message: String, default: String, offerBlock: Boolean): String? {
        // Blocking the UI thread on its own dialog would never return.
        if (Looper.myLooper() == Looper.getMainLooper()) return null
        val activity = host?.get() ?: return null
        if (activity.isFinishing || activity.isDestroyed) return null
        val answer = AtomicReference<String?>(null)
        val done = CountDownLatch(1)
        Handler(Looper.getMainLooper()).post {
            try {
                if (activity.isFinishing || activity.isDestroyed) {
                    done.countDown()
                    return@post
                }
                val pad = (20 * activity.resources.displayMetrics.density).toInt()
                val box = LinearLayout(activity).apply {
                    orientation = LinearLayout.VERTICAL
                    setPadding(pad, pad / 2, pad, 0)
                }
                val input = if (kind == PROMPT) {
                    EditText(activity).apply {
                        setText(default)
                        setSelection(text.length)
                        inputType = InputType.TYPE_CLASS_TEXT
                        isSingleLine = true
                        box.addView(this)
                    }
                } else {
                    null
                }
                val block = if (offerBlock) {
                    CheckBox(activity).apply {
                        text = activity.getString(R.string.js_dialog_block)
                        box.addView(this)
                    }
                } else {
                    null
                }
                fun finish(ok: Boolean) {
                    val blockFlag = if (block?.isChecked == true) '1' else '0'
                    val okFlag = if (ok) '1' else '0'
                    val text = if (ok && input != null) input.text.toString() else ""
                    answer.set("$okFlag$blockFlag$text")
                    done.countDown()
                }
                val builder = AlertDialog.Builder(activity)
                    .setTitle(activity.getString(R.string.js_dialog_title, origin))
                    .setMessage(message)
                    .setPositiveButton(android.R.string.ok) { _, _ -> finish(true) }
                    .setOnCancelListener { finish(false) }
                if (kind == CONFIRM || kind == PROMPT) {
                    builder.setNegativeButton(android.R.string.cancel) { _, _ -> finish(false) }
                }
                if (input != null || block != null) builder.setView(box)
                val dialog = builder.create()
                dialog.setCanceledOnTouchOutside(false)
                dialog.setOnDismissListener { if (done.count > 0L) finish(kind == ALERT) }
                dialog.show()
            } catch (_: Throwable) {
                done.countDown()
            }
        }
        // A page left on its dialog for ten minutes gets it dismissed.
        if (!done.await(10, TimeUnit.MINUTES)) return null
        return answer.get()
    }
}
