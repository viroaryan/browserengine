package com.nirvana.browser.ui

import com.nirvana.browser.ui.home.HomeController
import org.junit.Assert.assertEquals
import org.junit.Test

class ShortcutMoveTest {
    @Test
    fun movesOneItemAndKeepsTheRestInOrder() {
        val l = listOf("a", "b", "c", "d")
        assertEquals(listOf("b", "a", "c", "d"), HomeController.moved(l, 1, 0))
        assertEquals(listOf("a", "c", "b", "d"), HomeController.moved(l, 1, 2))
        assertEquals(listOf("b", "c", "d", "a"), HomeController.moved(l, 0, 3))
    }

    @Test
    fun outOfRangeMovesChangeNothing() {
        val l = listOf("a", "b")
        assertEquals(l, HomeController.moved(l, 0, 5))
        assertEquals(l, HomeController.moved(l, -1, 0))
        assertEquals(l, HomeController.moved(l, 1, 1))
    }
}
