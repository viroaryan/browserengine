package com.nirvana.browser.engine

import androidx.appcompat.app.AlertDialog
import android.content.Context
import org.json.JSONObject

/**
 * The picker a tap on a page's `<select>` opens: a list of its options, one choice for a
 * plain select, check boxes for `<select multiple>`. The engine describes the select as
 * JSON (`{"multiple":bool,"options":[{"label","group","disabled","selected"}]}`) and takes
 * the pick back as option indices, firing the page's `input` and `change` events.
 */
object SelectPicker {
    fun show(context: Context, json: String, onPick: (List<Int>) -> Unit, onCancel: () -> Unit) {
        val parsed = try {
            JSONObject(json)
        } catch (_: Exception) {
            onCancel()
            return
        }
        val list = parsed.optJSONArray("options")
        if (list == null || list.length() == 0) {
            onCancel()
            return
        }
        val n = list.length()
        val labels = Array(n) { i ->
            val o = list.getJSONObject(i)
            val group = o.optString("group")
            val label = o.optString("label")
            if (group.isEmpty()) label else "$group: $label"
        }
        val disabled = BooleanArray(n) { list.getJSONObject(it).optBoolean("disabled") }
        val checked = BooleanArray(n) { list.getJSONObject(it).optBoolean("selected") }
        var answered = false
        val builder = AlertDialog.Builder(context)
        if (parsed.optBoolean("multiple")) {
            builder.setMultiChoiceItems(labels, checked) { dialog, which, isChecked ->
                if (disabled[which]) {
                    // A disabled option keeps its state.
                    (dialog as AlertDialog).listView.setItemChecked(which, !isChecked)
                } else {
                    checked[which] = isChecked
                }
            }
            builder.setPositiveButton(android.R.string.ok) { _, _ ->
                answered = true
                onPick((0 until n).filter { checked[it] })
            }
            builder.setNegativeButton(android.R.string.cancel, null)
        } else {
            val current = checked.indexOfFirst { it }
            builder.setSingleChoiceItems(labels, current) { dialog, which ->
                if (disabled[which]) {
                    val view = (dialog as AlertDialog).listView
                    if (current >= 0) view.setItemChecked(current, true) else view.clearChoices()
                    return@setSingleChoiceItems
                }
                answered = true
                dialog.dismiss()
                onPick(listOf(which))
            }
        }
        val dialog = builder.create()
        dialog.setOnDismissListener { if (!answered) onCancel() }
        dialog.show()
    }
}
