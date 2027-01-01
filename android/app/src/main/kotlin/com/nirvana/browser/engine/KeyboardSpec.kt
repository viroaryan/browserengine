package com.nirvana.browser.engine

import android.annotation.SuppressLint
import android.text.InputType
import android.view.inputmethod.EditorInfo

/**
 * The on-screen keyboard a page's text field asks for, as a browser picks it: the layout
 * from the field's `type` or `inputmode` (numbers, phone, email, web address), no
 * suggestions or learning for passwords, and the Enter key's label from `enterkeyhint`,
 * the field's kind and whether it sits in a form.
 */
object KeyboardSpec {
    data class Keyboard(val inputType: Int, val imeOptions: Int)

    private const val TEXT = InputType.TYPE_CLASS_TEXT
    private const val PLAIN = TEXT or InputType.TYPE_TEXT_VARIATION_WEB_EDIT_TEXT or InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
    private const val EMAIL = TEXT or InputType.TYPE_TEXT_VARIATION_WEB_EMAIL_ADDRESS
    private const val URL = TEXT or InputType.TYPE_TEXT_VARIATION_URI
    private const val PASSWORD = TEXT or InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD
    private const val PHONE = InputType.TYPE_CLASS_PHONE
    private const val NUMBER = InputType.TYPE_CLASS_NUMBER
    private const val DECIMAL = NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL
    private const val SIGNED_DECIMAL = DECIMAL or InputType.TYPE_NUMBER_FLAG_SIGNED
    private const val MULTI_LINE = TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or
        InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or InputType.TYPE_TEXT_FLAG_AUTO_CORRECT

    /**
     * The keyboard for a field. [type] is the input's `type` ("textarea" for a
     * textarea); [inputMode] and [enterKeyHint] are the attributes as written (lower
     * case, "" when absent). [hasNext] and [hasPrevious] say whether the form has another
     * text field after or before this one: a field that is not the form's last shows
     * Next, as in phone browsers.
     */
    // IME_FLAG_NO_PERSONALIZED_LEARNING is from API 26; keyboards on older Android
    // ignore flags they do not know.
    @SuppressLint("InlinedApi")
    fun of(
        type: String,
        inputMode: String,
        enterKeyHint: String,
        multiline: Boolean,
        inForm: Boolean,
        hasNext: Boolean = false,
        hasPrevious: Boolean = false,
    ): Keyboard {
        val password = type == "password"
        val byType = when {
            multiline -> MULTI_LINE
            password -> PASSWORD
            type == "email" -> EMAIL
            type == "url" -> URL
            type == "tel" -> PHONE
            type == "number" -> SIGNED_DECIMAL
            else -> PLAIN
        }
        // `inputmode` picks the layout, except for a password, which never shows what
        // is typed to the keyboard's suggestions.
        val layout = if (password) {
            byType
        } else {
            when (inputMode) {
                "numeric" -> NUMBER
                "decimal" -> DECIMAL
                "tel" -> PHONE
                "email" -> EMAIL
                "url" -> URL
                "text", "search" -> if (multiline) MULTI_LINE else PLAIN
                else -> byType
            }
        }
        val searchField = type == "search" || inputMode == "search"
        val action = when (enterKeyHint) {
            "enter" -> EditorInfo.IME_ACTION_UNSPECIFIED
            "done" -> EditorInfo.IME_ACTION_DONE
            "go" -> EditorInfo.IME_ACTION_GO
            "search" -> EditorInfo.IME_ACTION_SEARCH
            "send" -> EditorInfo.IME_ACTION_SEND
            "next" -> EditorInfo.IME_ACTION_NEXT
            "previous" -> EditorInfo.IME_ACTION_PREVIOUS
            else -> when {
                multiline -> EditorInfo.IME_ACTION_UNSPECIFIED
                searchField -> EditorInfo.IME_ACTION_SEARCH
                inForm && hasNext -> EditorInfo.IME_ACTION_NEXT
                inForm -> EditorInfo.IME_ACTION_GO
                else -> EditorInfo.IME_ACTION_DONE
            }
        }
        var options = action or EditorInfo.IME_FLAG_NO_FULLSCREEN
        // Keyboards that have arrow keys for moving between fields light them up.
        if (hasNext) options = options or EditorInfo.IME_FLAG_NAVIGATE_NEXT
        if (hasPrevious) options = options or EditorInfo.IME_FLAG_NAVIGATE_PREVIOUS
        // A new line, not an action, is what Enter means in a textarea.
        if (multiline && enterKeyHint.isEmpty()) options = options or EditorInfo.IME_FLAG_NO_ENTER_ACTION
        if (password) options = options or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        return Keyboard(layout, options)
    }
}
