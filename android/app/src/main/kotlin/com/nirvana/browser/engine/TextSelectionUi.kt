package com.nirvana.browser.engine

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.view.ActionMode
import android.view.Gravity
import android.view.Menu
import android.view.MenuItem
import android.view.MotionEvent
import android.view.View
import android.widget.PopupWindow
import org.json.JSONException
import org.json.JSONObject

/**
 * The selection a long press makes on a page's text, as phone browsers show it: two
 * handles to stretch it, and the floating toolbar with Copy, Share, Web search and
 * Select all. The engine keeps the selection (the page sees it too); this draws the
 * handles and the toolbar over the page and follows the page as it scrolls.
 */
class TextSelectionUi(private val host: View, private val actions: Actions) {
    interface Actions {
        fun dragHandle(start: Boolean, x: Float, y: Float): String?
        fun selectedText(): String?
        fun selectAll(): String?
        fun clear()
        fun webSearch(text: String)
    }

    private val density = host.resources.displayMetrics.density
    private val handleSize = (22 * density).toInt()
    private val startHandle = Handle(start = true)
    private val endHandle = Handle(start = false)
    private var actionMode: ActionMode? = null
    private val box = Rect()
    private var keepOnDestroy = false

    val isActive: Boolean get() = startHandle.popup.isShowing || actionMode != null

    /** Shows (or moves) the handles and the toolbar for the engine's selection JSON. */
    fun show(json: String?) {
        val spec = parse(json)
        if (spec == null) {
            dismiss(clearSelection = false)
            return
        }
        place(spec)
        if (actionMode == null) {
            actionMode = host.startActionMode(callback, ActionMode.TYPE_FLOATING)
        } else {
            actionMode?.invalidateContentRect()
        }
    }

    /** Follows the page after a scroll or a new frame: the handles move with the text. */
    fun follow(json: String?) {
        if (!isActive) return
        val spec = parse(json) ?: return dismiss(clearSelection = false)
        place(spec)
        actionMode?.invalidateContentRect()
    }

    /** Hides the handles and the toolbar; [clearSelection] also ends the engine's selection. */
    fun dismiss(clearSelection: Boolean = true) {
        startHandle.popup.dismiss()
        endHandle.popup.dismiss()
        val mode = actionMode
        actionMode = null
        keepOnDestroy = true
        mode?.finish()
        keepOnDestroy = false
        if (clearSelection) actions.clear()
    }

    private data class Spec(val sx: Float, val sy: Float, val sh: Float, val ex: Float, val ey: Float, val eh: Float, val box: Rect)

    private fun parse(json: String?): Spec? {
        if (json.isNullOrEmpty()) return null
        return try {
            val o = JSONObject(json)
            val s = o.getJSONArray("start")
            val e = o.getJSONArray("end")
            val b = o.getJSONArray("box")
            Spec(
                s.getDouble(0).toFloat(), s.getDouble(1).toFloat(), s.getDouble(2).toFloat(),
                e.getDouble(0).toFloat(), e.getDouble(1).toFloat(), e.getDouble(2).toFloat(),
                Rect(b.getDouble(0).toInt(), b.getDouble(1).toInt(), b.getDouble(2).toInt(), b.getDouble(3).toInt()),
            )
        } catch (_: JSONException) {
            null
        }
    }

    private fun place(spec: Spec) {
        box.set(spec.box)
        val loc = IntArray(2)
        host.getLocationInWindow(loc)
        startHandle.moveTo(loc[0] + spec.sx, loc[1] + spec.sy + spec.sh, spec.sh)
        endHandle.moveTo(loc[0] + spec.ex, loc[1] + spec.ey + spec.eh, spec.eh)
    }

    private val callback = object : ActionMode.Callback2() {
        override fun onCreateActionMode(mode: ActionMode, menu: Menu): Boolean {
            menu.add(Menu.NONE, ID_COPY, 0, android.R.string.copy).setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS)
            menu.add(Menu.NONE, ID_SHARE, 1, "Share").setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS)
            menu.add(Menu.NONE, ID_SEARCH, 2, "Web search").setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS)
            menu.add(Menu.NONE, ID_SELECT_ALL, 3, android.R.string.selectAll).setShowAsAction(MenuItem.SHOW_AS_ACTION_IF_ROOM)
            return true
        }

        override fun onPrepareActionMode(mode: ActionMode, menu: Menu) = false

        override fun onActionItemClicked(mode: ActionMode, item: MenuItem): Boolean {
            val text = actions.selectedText().orEmpty()
            when (item.itemId) {
                ID_COPY -> {
                    val cm = host.context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                    cm?.setPrimaryClip(ClipData.newPlainText("text", text))
                    dismiss()
                }
                ID_SHARE -> {
                    val send = Intent(Intent.ACTION_SEND).apply {
                        type = "text/plain"
                        putExtra(Intent.EXTRA_TEXT, text)
                    }
                    host.context.startActivity(Intent.createChooser(send, null))
                    dismiss()
                }
                ID_SEARCH -> {
                    dismiss()
                    if (text.isNotBlank()) actions.webSearch(text.take(400))
                }
                ID_SELECT_ALL -> show(actions.selectAll())
                else -> return false
            }
            return true
        }

        override fun onDestroyActionMode(mode: ActionMode) {
            // Back, or a tap outside the toolbar, ends the selection.
            if (actionMode === mode) {
                actionMode = null
                if (!keepOnDestroy) dismiss()
            }
        }

        override fun onGetContentRect(mode: ActionMode, view: View, outRect: Rect) {
            outRect.set(box)
        }
    }

    /** One handle: a drop under the selection's start or end, dragged with a finger. */
    private inner class Handle(val start: Boolean) {
        val view = HandleView(host.context, start)
        val popup = PopupWindow(view, handleSize, handleSize, false).apply {
            isClippingEnabled = false
            isTouchable = true
        }
        private var lineHeight = 0f
        private var grabDx = 0f
        private var grabDy = 0f

        init {
            view.setOnTouchListener { _, ev -> drag(ev) }
        }

        fun moveTo(windowX: Float, windowY: Float, line: Float) {
            lineHeight = line
            // The start handle's point is its top right corner, the end handle's its top left.
            val x = (if (start) windowX - handleSize else windowX).toInt()
            val y = windowY.toInt()
            if (popup.isShowing) popup.update(x, y, -1, -1) else popup.showAtLocation(host, Gravity.NO_GRAVITY, x, y)
        }

        private fun drag(ev: MotionEvent): Boolean {
            when (ev.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    grabDx = ev.x - if (start) handleSize.toFloat() else 0f
                    grabDy = ev.y
                    actionMode?.hide(Long.MAX_VALUE)
                }
                MotionEvent.ACTION_MOVE -> {
                    val loc = IntArray(2)
                    host.getLocationOnScreen(loc)
                    // The point above the handle, in the middle of the line it marks.
                    val x = ev.rawX - grabDx - loc[0]
                    val y = ev.rawY - grabDy - loc[1] - lineHeight / 2f
                    show(actions.dragHandle(start, x, y))
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> actionMode?.hide(0)
            }
            return true
        }
    }

    private class HandleView(context: Context, private val start: Boolean) : View(context) {
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.rgb(26, 115, 232) }
        private val path = Path()

        override fun onDraw(canvas: Canvas) {
            val w = width.toFloat()
            val r = w / 2f
            path.reset()
            path.addCircle(r, r, r, Path.Direction.CW)
            // The square corner points at the text: top right for the start, top left for the end.
            if (start) path.addRect(r, 0f, w, r, Path.Direction.CW) else path.addRect(0f, 0f, r, r, Path.Direction.CW)
            canvas.drawPath(path, paint)
        }
    }

    private companion object {
        const val ID_COPY = 1
        const val ID_SHARE = 2
        const val ID_SEARCH = 3
        const val ID_SELECT_ALL = 4
    }
}
