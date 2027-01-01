package com.nirvana.browser

import com.nirvana.browser.engine.EngineInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class EngineInfoTest {
    @Test
    fun commitOfStripsTimeAndDirtyMark() {
        assertEquals("a1b2c3d", EngineInfo.commitOf("a1b2c3d-dirty · built 2027-01-01 10:20 UTC"))
        assertEquals("a1b2c3d", EngineInfo.commitOf("a1b2c3d · built 2027-01-01 10:20 UTC"))
    }

    @Test
    fun sameCommitToleratesHashLengths() {
        assertTrue(EngineInfo.sameCommit("a1b2c3d", "a1b2c3d4e"))
        assertTrue(EngineInfo.sameCommit("a1b2c3d-dirty", "a1b2c3d"))
        assertFalse(EngineInfo.sameCommit("a1b2c3d", "ffb2c3d"))
        assertFalse(EngineInfo.sameCommit("unknown", "unknown"))
    }
}
