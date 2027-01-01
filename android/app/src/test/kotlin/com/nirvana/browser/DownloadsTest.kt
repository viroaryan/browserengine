package com.nirvana.browser

import com.nirvana.browser.engine.Downloads
import org.junit.Assert.assertEquals
import org.junit.Test

class DownloadsTest {
    @Test
    fun aSecondFileUnderTheSameNameIsNumbered() {
        assertEquals("sales (1).csv", Downloads.numberedName("sales.csv", 1))
        assertEquals("archive.tar (2).gz", Downloads.numberedName("archive.tar.gz", 2))
        assertEquals("README (3)", Downloads.numberedName("README", 3))
        // A name that starts with a dot has no extension to keep apart.
        assertEquals(".env (1)", Downloads.numberedName(".env", 1))
    }
}
