package com.nirvana.browser

import android.app.Application
import androidx.appcompat.app.AppCompatDelegate
import com.nirvana.browser.data.BrowserPrefs
import com.nirvana.browser.ui.theme.BrowserTheme

/** Applies the chosen theme to dialogs and sheets before the first screen draws. */
class NirvanaApp : Application() {
    override fun onCreate() {
        super.onCreate()
        AppCompatDelegate.setDefaultNightMode(BrowserTheme.nightModeFor(BrowserPrefs(this).appTheme))
    }
}
