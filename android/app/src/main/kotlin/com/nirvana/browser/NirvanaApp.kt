package com.nirvana.browser

import android.app.Activity
import android.app.Application
import android.os.Bundle
import androidx.appcompat.app.AppCompatDelegate
import com.nirvana.browser.data.BrowserPrefs
import com.nirvana.browser.engine.ProfileStore
import com.nirvana.browser.ui.theme.BrowserTheme
import java.io.File

/**
 * Applies the chosen theme to dialogs and sheets before the first screen draws, and loads
 * the saved browsing profile (cookies, localStorage) so sign-ins survive a restart.
 */
class NirvanaApp : Application() {
    override fun onCreate() {
        super.onCreate()
        com.nirvana.browser.engine.DiagLog.init(this)
        AppCompatDelegate.setDefaultNightMode(BrowserTheme.nightModeFor(BrowserPrefs(this).appTheme))
        ProfileStore.open(File(filesDir, "profile"))
        registerActivityLifecycleCallbacks(object : ActivityLifecycleCallbacks {
            override fun onActivityPaused(activity: Activity) = ProfileStore.flushAsync()
            override fun onActivityStopped(activity: Activity) = ProfileStore.flushAsync()
            override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) {}
            override fun onActivityStarted(activity: Activity) {}
            override fun onActivityResumed(activity: Activity) {}
            override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) {}
            override fun onActivityDestroyed(activity: Activity) {}
        })
    }
}
