package com.nirvana.browser

import android.text.InputType
import android.view.inputmethod.EditorInfo
import com.nirvana.browser.engine.KeyboardSpec
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class KeyboardSpecTest {
    private fun kb(type: String, mode: String = "", hint: String = "", multiline: Boolean = false, inForm: Boolean = false) =
        KeyboardSpec.of(type, mode, hint, multiline, inForm)

    private fun action(k: KeyboardSpec.Keyboard) = k.imeOptions and EditorInfo.IME_MASK_ACTION

    @Test
    fun layoutFollowsTheFieldType() {
        assertEquals(InputType.TYPE_CLASS_PHONE, kb("tel").inputType)
        assertEquals(InputType.TYPE_CLASS_NUMBER, kb("number").inputType and InputType.TYPE_MASK_CLASS)
        assertEquals(
            InputType.TYPE_TEXT_VARIATION_WEB_EMAIL_ADDRESS,
            kb("email").inputType and InputType.TYPE_MASK_VARIATION,
        )
        assertEquals(InputType.TYPE_TEXT_VARIATION_URI, kb("url").inputType and InputType.TYPE_MASK_VARIATION)
        assertTrue(kb("textarea", multiline = true).inputType and InputType.TYPE_TEXT_FLAG_MULTI_LINE != 0)
    }

    @Test
    fun inputModeOverridesTheLayoutButNotForPasswords() {
        assertEquals(InputType.TYPE_CLASS_NUMBER, kb("text", mode = "numeric").inputType)
        val pin = kb("password", mode = "numeric")
        assertEquals(InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD, pin.inputType and InputType.TYPE_MASK_VARIATION)
        assertTrue(pin.imeOptions and EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING != 0)
    }

    @Test
    fun enterKeyLabel() {
        assertEquals(EditorInfo.IME_ACTION_SEARCH, action(kb("search", inForm = true)))
        assertEquals(EditorInfo.IME_ACTION_GO, action(kb("text", inForm = true)))
        assertEquals(EditorInfo.IME_ACTION_DONE, action(kb("text")))
        assertEquals(EditorInfo.IME_ACTION_SEND, action(kb("text", hint = "send", inForm = true)))
        val area = kb("textarea", multiline = true, inForm = true)
        assertEquals(EditorInfo.IME_ACTION_UNSPECIFIED, action(area))
        assertTrue(area.imeOptions and EditorInfo.IME_FLAG_NO_ENTER_ACTION != 0)
    }

    @Test
    fun aFieldWithAnotherAfterItShowsNext() {
        val first = KeyboardSpec.of("email", "", "", multiline = false, inForm = true, hasNext = true)
        assertEquals(EditorInfo.IME_ACTION_NEXT, action(first))
        assertTrue(first.imeOptions and EditorInfo.IME_FLAG_NAVIGATE_NEXT != 0)
        val last = KeyboardSpec.of("password", "", "", multiline = false, inForm = true, hasPrevious = true)
        assertEquals(EditorInfo.IME_ACTION_GO, action(last))
        assertTrue(last.imeOptions and EditorInfo.IME_FLAG_NAVIGATE_PREVIOUS != 0)
        // The page's own choice wins, and a search box keeps Search.
        assertEquals(EditorInfo.IME_ACTION_DONE, action(KeyboardSpec.of("text", "", "done", false, true, hasNext = true)))
        assertEquals(EditorInfo.IME_ACTION_SEARCH, action(KeyboardSpec.of("search", "", "", false, true, hasNext = true)))
        assertEquals(EditorInfo.IME_ACTION_PREVIOUS, action(KeyboardSpec.of("text", "", "previous", false, false)))
    }
}
