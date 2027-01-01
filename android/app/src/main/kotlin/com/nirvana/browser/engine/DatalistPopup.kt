package com.nirvana.browser.engine

import android.view.View
import android.widget.ArrayAdapter
import android.widget.ListPopupWindow
import android.widget.PopupWindow
import org.json.JSONArray
import org.json.JSONException

/**
 * The suggestions of a page field's `<datalist>`, in a list under the field as the user
 * types, as browsers show them. A pick fills the field; the keyboard stays open.
 */
class DatalistPopup(private val anchor: View, private val onPick: (String) -> Unit) {
    private val popup = ListPopupWindow(anchor.context)
    private var values: List<String> = emptyList()

    init {
        popup.anchorView = anchor
        popup.isModal = false
        popup.inputMethodMode = PopupWindow.INPUT_METHOD_NEEDED
        popup.setOnItemClickListener { _, _, position, _ ->
            val value = values.getOrNull(position)
            dismiss()
            if (value != null) onPick(value)
        }
    }

    /**
     * Shows the suggestions in [json] (`[{"value","label"?}]`) under the field at
     * [bounds] (x, y, width, height in this view's pixels), or hides the list when there
     * are none.
     */
    fun update(json: String?, bounds: FloatArray?) {
        val items = parse(json)
        if (items.isEmpty() || bounds == null || bounds.size < 4) {
            dismiss()
            return
        }
        values = items.map { it.first }
        val rows = items.map { (value, label) -> if (label.isNullOrEmpty()) value else "$value\n$label" }
        popup.setAdapter(ArrayAdapter(anchor.context, android.R.layout.simple_list_item_1, rows))
        val minWidth = (160 * anchor.resources.displayMetrics.density).toInt()
        popup.width = bounds[2].toInt().coerceAtLeast(minWidth)
        popup.horizontalOffset = bounds[0].toInt()
        // The list opens under its anchor, this whole view: move it up to the field's
        // bottom edge.
        popup.verticalOffset = (bounds[1] + bounds[3]).toInt() - anchor.height
        popup.show()
    }

    fun dismiss() {
        if (popup.isShowing) popup.dismiss()
    }

    private fun parse(json: String?): List<Pair<String, String?>> {
        if (json.isNullOrEmpty()) return emptyList()
        return try {
            val array = JSONArray(json)
            (0 until array.length()).map { i ->
                val o = array.getJSONObject(i)
                Pair(o.optString("value"), if (o.has("label")) o.optString("label") else null)
            }.filter { it.first.isNotEmpty() }
        } catch (_: JSONException) {
            emptyList()
        }
    }
}
