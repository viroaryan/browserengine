package com.nirvana.browser.notify

import android.Manifest
import android.app.Activity
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.appcompat.app.AlertDialog
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.nirvana.browser.R
import com.nirvana.browser.engine.SitePermissionsBridge
import org.json.JSONObject

/**
 * Shows what a page asks for: the "Allow notifications?" prompt, and the page's
 * notifications in the system shade. Clicks on a notification reopen the app and are
 * reported to the page through [onNotificationIntent].
 */
class SiteRequestPresenter(
    private val activity: Activity,
    /** Runs [block] on the engine's thread (answers re-enter the page). */
    private val runOnEngine: (block: () -> Unit) -> Unit,
) {
    private var promptShowing = false
    private val queuedPrompts = ArrayDeque<Triple<Long, String, String>>()

    /** Handles one `takeSiteRequests` JSON for [tabId]. Call on the main thread. */
    fun handle(tabId: Long, json: String) {
        val obj = runCatching { JSONObject(json) }.getOrNull() ?: return
        obj.optJSONArray("prompts")?.let { prompts ->
            for (i in 0 until prompts.length()) {
                val p = prompts.optJSONObject(i) ?: continue
                queuedPrompts.addLast(Triple(tabId, p.optString("origin"), p.optString("kind")))
            }
        }
        showNextPrompt()
        obj.optJSONArray("notifications")?.let { notes ->
            for (i in 0 until notes.length()) {
                val n = notes.optJSONObject(i) ?: continue
                post(tabId, n)
            }
        }
        obj.optJSONArray("closed")?.let { closed ->
            val nm = NotificationManagerCompat.from(activity)
            for (i in 0 until closed.length()) nm.cancel(TAG, notificationKey(tabId, closed.optLong(i)))
        }
    }

    private fun showNextPrompt() {
        if (promptShowing || activity.isFinishing) return
        val (tabId, origin, kind) = queuedPrompts.removeFirstOrNull() ?: return
        if (kind != "notifications") {
            answer(tabId, origin, kind, SitePermissionsBridge.ANSWER_BLOCK)
            showNextPrompt()
            return
        }
        promptShowing = true
        val host = origin.substringAfter("://")
        var answered = false
        AlertDialog.Builder(activity)
            .setTitle(activity.getString(R.string.site_notifications_prompt_title, host))
            .setMessage(R.string.site_notifications_prompt_message)
            .setPositiveButton(R.string.site_permission_allow) { _, _ ->
                answered = true
                ensureSystemPermission()
                answer(tabId, origin, kind, SitePermissionsBridge.ANSWER_ALLOW)
            }
            .setNegativeButton(R.string.site_permission_block) { _, _ ->
                answered = true
                answer(tabId, origin, kind, SitePermissionsBridge.ANSWER_BLOCK)
            }
            .setOnDismissListener {
                if (!answered) answer(tabId, origin, kind, SitePermissionsBridge.ANSWER_DISMISSED)
                promptShowing = false
                showNextPrompt()
            }
            .show()
    }

    private fun answer(tabId: Long, origin: String, kind: String, answer: Int) {
        runOnEngine {
            // A tab frozen while the prompt was up has no live page; keep the decision anyway.
            if (!SitePermissionsBridge.answerPermission(tabId, origin, kind, answer) &&
                answer != SitePermissionsBridge.ANSWER_DISMISSED
            ) {
                SitePermissionsBridge.setSitePermission(origin, kind, answer)
            }
        }
    }

    /** Android 13+ needs the app's own notification permission before anything shows. */
    private fun ensureSystemPermission() {
        if (Build.VERSION.SDK_INT >= 33 &&
            ContextCompat.checkSelfPermission(activity, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            ActivityCompat.requestPermissions(activity, arrayOf(Manifest.permission.POST_NOTIFICATIONS), REQUEST_CODE)
        }
    }

    private fun ensureChannel() {
        if (Build.VERSION.SDK_INT < 26) return
        val nm = activity.getSystemService(NotificationManager::class.java) ?: return
        if (nm.getNotificationChannel(CHANNEL_ID) == null) {
            nm.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_ID,
                    activity.getString(R.string.site_notifications_channel),
                    NotificationManager.IMPORTANCE_DEFAULT,
                )
            )
        }
    }

    private fun post(tabId: Long, n: JSONObject) {
        if (Build.VERSION.SDK_INT >= 33 &&
            ContextCompat.checkSelfPermission(activity, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        ensureChannel()
        val id = n.optLong("id")
        val host = n.optString("origin").substringAfter("://")
        val open = Intent(activity, activity.javaClass).apply {
            action = ACTION_NOTIFICATION_CLICK
            putExtra(EXTRA_TAB_ID, tabId)
            putExtra(EXTRA_NOTIFICATION_ID, id)
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pending = PendingIntent.getActivity(
            activity,
            notificationKey(tabId, id),
            open,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = NotificationCompat.Builder(activity, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_nirvana)
            .setContentTitle(n.optString("title"))
            .setContentText(n.optString("body"))
            .setSubText(host)
            .setStyle(NotificationCompat.BigTextStyle().bigText(n.optString("body")))
            .setAutoCancel(true)
            .setSilent(n.optBoolean("silent"))
            .setContentIntent(pending)
        try {
            NotificationManagerCompat.from(activity).notify(TAG, notificationKey(tabId, id), builder.build())
        } catch (_: SecurityException) {
        }
    }

    /** Reports a tapped notification to its page. Returns true when [intent] was one. */
    fun onNotificationIntent(intent: Intent?): Boolean {
        if (intent?.action != ACTION_NOTIFICATION_CLICK) return false
        val tabId = intent.getLongExtra(EXTRA_TAB_ID, 0L)
        val id = intent.getLongExtra(EXTRA_NOTIFICATION_ID, 0L)
        if (tabId != 0L && id > 0L) {
            runOnEngine { SitePermissionsBridge.notificationEvent(tabId, id, "click") }
        }
        return true
    }

    private fun notificationKey(tabId: Long, id: Long): Int = ((tabId shl 20) xor id).toInt()

    companion object {
        private const val TAG = "site"
        private const val CHANNEL_ID = "site_notifications"
        private const val REQUEST_CODE = 4107
        const val ACTION_NOTIFICATION_CLICK = "com.nirvana.browser.SITE_NOTIFICATION_CLICK"
        const val EXTRA_TAB_ID = "site_notification_tab"
        const val EXTRA_NOTIFICATION_ID = "site_notification_id"
    }
}
