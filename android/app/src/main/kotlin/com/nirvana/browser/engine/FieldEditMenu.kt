package com.nirvana.browser.engine

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Rect
import android.view.ActionMode
import android.view.Menu
import android.view.MenuItem
import android.view.View
import org.json.JSONException
import org.json.JSONObject

/**
 * The floating toolbar over a text field, as phone browsers show it after a long press:
 * Cut, Copy, Paste and Select all. The engine holds the field's text and selection; this
 * only shows the toolbar above the field and passes the chosen action on.
 */
class FieldEditMenu(private val host: View, private val actions: Actions) {
    interface Actions {
        fun selectedText(): String?
        fun cut(): String?
        fun paste(text: String)
        fun selectAll(): String?
    }

    private var actionMode: ActionMode? = null
    private val box = Rect()
    private var selected = false
    private var copyAllowed = true

    val isActive: Boolean get() = actionMode != null

    /** Shows (or updates) the toolbar for the engine's field menu JSON; null hides it. */
    fun show(json: String?) {
        if (!parse(json)) {
            dismiss()
            return
        }
        val mode = actionMode
        if (mode == null) {
            actionMode = host.startActionMode(callback, ActionMode.TYPE_FLOATING)
        } else {
            mode.invalidate()
            mode.invalidateContentRect()
        }
    }

    fun dismiss() {
        val mode = actionMode
        actionMode = null
        mode?.finish()
    }

    private fun parse(json: String?): Boolean {
        if (json.isNullOrEmpty()) return false
        return try {
            val o = JSONObject(json)
            val b = o.getJSONArray("box")
            box.set(b.getInt(0), b.getInt(1), b.getInt(2), b.getInt(3))
            selected = o.optBoolean("selected")
            copyAllowed = o.optBoolean("copy", true)
            true
        } catch (_: JSONException) {
            false
        }
    }

    private fun clipboard() = host.context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager

    private fun clipText(): String? =
        clipboard()?.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(host.context)?.toString()

    private val callback = object : ActionMode.Callback2() {
        override fun onCreateActionMode(mode: ActionMode, menu: Menu): Boolean {
            build(menu)
            return true
        }

        override fun onPrepareActionMode(mode: ActionMode, menu: Menu): Boolean {
            menu.clear()
            build(menu)
            return true
        }

        private fun build(menu: Menu) {
            var order = 0
            if (selected && copyAllowed) {
                menu.add(Menu.NONE, ID_CUT, order++, android.R.string.cut).setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS)
                menu.add(Menu.NONE, ID_COPY, order++, android.R.string.copy).setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS)
            }
            if (clipboard()?.hasPrimaryClip() == true) {
                menu.add(Menu.NONE, ID_PASTE, order++, android.R.string.paste).setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS)
            }
            menu.add(Menu.NONE, ID_SELECT_ALL, order, android.R.string.selectAll).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
        }

        override fun onActionItemClicked(mode: ActionMode, item: MenuItem): Boolean {
            when (item.itemId) {
                ID_CUT -> {
                    actions.cut()?.let { clipboard()?.setPrimaryClip(ClipData.newPlainText("text", it)) }
                    dismiss()
                }
                ID_COPY -> {
                    actions.selectedText()?.let { clipboard()?.setPrimaryClip(ClipData.newPlainText("text", it)) }
                    dismiss()
                }
                ID_PASTE -> {
                    clipText()?.let { actions.paste(it) }
                    dismiss()
                }
                ID_SELECT_ALL -> show(actions.selectAll())
                else -> return false
            }
            return true
        }

        override fun onDestroyActionMode(mode: ActionMode) {
            if (actionMode === mode) actionMode = null
        }

        override fun onGetContentRect(mode: ActionMode, view: View, outRect: Rect) {
            outRect.set(box)
        }
    }

    private companion object {
        const val ID_CUT = 1
        const val ID_COPY = 2
        const val ID_PASTE = 3
        const val ID_SELECT_ALL = 4
    }
}
