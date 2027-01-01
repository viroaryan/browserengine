package com.nirvana.browser.data

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QrCodeTest {

    /** The modules a reference QR encoder gives for this address (level M, mask 2). */
    private val tajMahalMask2 = listOf(
            "11111110001101001001101111111",
            "10000010010000011110101000001",
            "10111010101100010011101011101",
            "10111010110101110101001011101",
            "10111010110000001011101011101",
            "10000010101100011100001000001",
            "11111110101010101010101111111",
            "00000000111100111001100000000",
            "10111110000001100111001111100",
            "01111101010101011111011110001",
            "11100111000010111100111100000",
            "11001101101110001000000111010",
            "11011011100000001100000101100",
            "11001100111011011001111110001",
            "00110111001101110100111001100",
            "01100001100101000000001100010",
            "11011010110010100101000001100",
            "10001101111010001111111010101",
            "10011111011010011010011000100",
            "10011100101100110000100100010",
            "10110011100000010100111110111",
            "00000000110001101110100011111",
            "11111110001001110111101011100",
            "10000010100001011001100010001",
            "10111010111110111100111110100",
            "10111010111100011111000001111",
            "10111010110110111011001111110",
            "10000010011100001000110111010",
            "11111110111010100111010110100"
    )

    @Test
    fun matchesAReferenceEncoderModuleForModule() {
        val q = QrCode.encode("https://en.wikipedia.org/wiki/Taj_Mahal", forcedMask = 2)!!
        assertEquals(3, q.version)
        assertEquals(29, q.size)
        val rows = (0 until q.size).map { y -> (0 until q.size).joinToString("") { x -> if (q.isDark(x, y)) "1" else "0" } }
        assertEquals(tajMahalMask2, rows)
    }

    @Test
    fun picksTheSmallestVersionAndAMask() {
        assertEquals(1, QrCode.encode("hi")!!.version)
        val long = QrCode.encode("a".repeat(400))!!
        assertEquals(15, long.version)
        assertTrue(long.mask in 0..7)
    }

    @Test
    fun finderPatternsSitInThreeCorners() {
        val q = QrCode.encode("https://example.com")!!
        for ((cx, cy) in listOf(0 to 0, q.size - 7 to 0, 0 to q.size - 7)) {
            assertTrue(q.isDark(cx, cy))
            assertTrue(!q.isDark(cx + 1, cy + 1))
            assertTrue(q.isDark(cx + 3, cy + 3))
        }
    }

    @Test
    fun tooMuchTextGivesNoCode() {
        assertNull(QrCode.encode("x".repeat(2400)))
    }
}
