package com.nirvana.browser.ui

import com.nirvana.browser.R
import com.nirvana.browser.ui.home.HomeController
import org.junit.Assert.assertEquals
import org.junit.Test

class HomeGreetingTest {
    @Test
    fun greetingFollowsTheClock() {
        assertEquals(R.string.greeting_night, HomeController.greetingRes(3))
        assertEquals(R.string.greeting_morning, HomeController.greetingRes(5))
        assertEquals(R.string.greeting_morning, HomeController.greetingRes(11))
        assertEquals(R.string.greeting_afternoon, HomeController.greetingRes(12))
        assertEquals(R.string.greeting_evening, HomeController.greetingRes(17))
        assertEquals(R.string.greeting_evening, HomeController.greetingRes(22))
        assertEquals(R.string.greeting_night, HomeController.greetingRes(23))
    }
}
