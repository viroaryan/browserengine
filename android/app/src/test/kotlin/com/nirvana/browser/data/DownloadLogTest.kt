package com.nirvana.browser.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class DownloadLogTest {

    @Test
    fun entriesSurviveARoundTrip() {
        val list = listOf(
            DownloadLog.Entry("report.pdf", "https://example.com/r.pdf", "application/pdf", 1_700_000_000_000L, managerId = 42),
            DownloadLog.Entry("export\u001Fodd\nname.csv", "blob:https://app.test/1", "text/csv", 1_700_000_100_000L,
                contentUri = "content://media/external/downloads/7", size = 2048)
        )
        val back = DownloadLog.decode(DownloadLog.encode(list))
        assertEquals(2, back.size)
        assertEquals("report.pdf", back[0].name)
        assertEquals(42L, back[0].managerId)
        assertEquals("export odd name.csv", back[1].name)
        assertEquals("content://media/external/downloads/7", back[1].contentUri)
        assertEquals(2048L, back[1].size)
        assertEquals(-1L, back[1].managerId)
    }

    @Test
    fun brokenLinesAreSkipped() {
        assertTrue(DownloadLog.decode("").isEmpty())
        assertTrue(DownloadLog.decode("just text\nmore").isEmpty())
    }

    @Test
    fun kindsComeFromTypeOrExtension() {
        assertEquals(DownloadLog.Kind.PDF, DownloadLog.kindOf("a.PDF", ""))
        assertEquals(DownloadLog.Kind.IMAGE, DownloadLog.kindOf("photo", "image/png"))
        assertEquals(DownloadLog.Kind.APP, DownloadLog.kindOf("nirvana.apk", ""))
        assertEquals(DownloadLog.Kind.ARCHIVE, DownloadLog.kindOf("src.tar.gz", ""))
        assertEquals(DownloadLog.Kind.VIDEO, DownloadLog.kindOf("clip.mp4", ""))
        assertEquals(DownloadLog.Kind.DOCUMENT, DownloadLog.kindOf("notes.docx", ""))
        assertEquals(DownloadLog.Kind.OTHER, DownloadLog.kindOf("data.bin", "application/octet-stream"))
    }

    @Test
    fun sizesReadLikeAFileApp() {
        assertEquals("", DownloadLog.sizeLabel(-1))
        assertEquals("512 B", DownloadLog.sizeLabel(512))
        assertEquals("1.5 KB", DownloadLog.sizeLabel(1536))
        assertEquals("2 MB", DownloadLog.sizeLabel(2L * 1024 * 1024))
        assertEquals("120 MB", DownloadLog.sizeLabel(120L * 1024 * 1024 + 5000))
    }
}
