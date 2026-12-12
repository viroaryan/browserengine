package com.nirvana.browser.engine

// Trigger the shared native load in this file's class initializer.
@Suppress("unused")
private val nativeLibraryLoaded = runCatching { NativeLibrary.ensure() }

/**
 * Site permissions (notifications) and web notifications. A page's requests are drained
 * from the engine with [takeSiteRequests]; the app shows the prompt or the system
 * notification and reports the answer or a click back.
 */
object SitePermissionsBridge {
    const val ANSWER_ALLOW = 1
    const val ANSWER_BLOCK = 0
    const val ANSWER_DISMISSED = -1

    /** JSON of what the page in [tabId] waits on, or null when nothing waits. */
    fun takeSiteRequests(tabId: Long): String? =
        if (NativeLibrary.isLoaded) nativeTakeSiteRequests(tabId) else null

    fun answerPermission(tabId: Long, origin: String, kind: String, answer: Int): Boolean =
        NativeLibrary.isLoaded && nativeAnswerPermission(tabId, origin, kind, answer)

    fun notificationEvent(tabId: Long, id: Long, event: String): Boolean =
        NativeLibrary.isLoaded && nativeNotificationEvent(tabId, id, event)

    /** Saved decisions as JSON `[{"origin","kind","allowed"}]`. */
    fun listSitePermissions(): String =
        if (NativeLibrary.isLoaded) nativeListSitePermissions() ?: "[]" else "[]"

    /** [allowed]: 1 allow, 0 block, -1 forget so the site may ask again. */
    fun setSitePermission(origin: String, kind: String, allowed: Int) {
        if (NativeLibrary.isLoaded) nativeSetSitePermission(origin, kind, allowed)
    }

    @JvmStatic private external fun nativeTakeSiteRequests(enginePtr: Long): String?
    @JvmStatic private external fun nativeAnswerPermission(enginePtr: Long, origin: String, kind: String, answer: Int): Boolean
    @JvmStatic private external fun nativeNotificationEvent(enginePtr: Long, id: Long, event: String): Boolean
    @JvmStatic private external fun nativeListSitePermissions(): String?
    @JvmStatic private external fun nativeSetSitePermission(origin: String, kind: String, allowed: Int)
}
