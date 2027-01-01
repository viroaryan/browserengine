package com.nirvana.browser.engine

import androidx.appcompat.app.AlertDialog
import android.app.DatePickerDialog
import android.app.TimePickerDialog
import android.content.Context
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.text.Editable
import android.text.InputType
import android.text.TextWatcher
import android.view.View
import android.widget.EditText
import android.widget.GridLayout
import android.widget.LinearLayout
import com.nirvana.browser.R
import org.json.JSONObject
import java.util.Calendar
import java.util.Locale
import java.util.TimeZone

/**
 * The picker a tap on a page's date, time or colour field opens. The engine describes the
 * field as JSON (`{"type","value","min","max","step"}`) and takes the pick back as the
 * field's value string (`2026-12-31`, `09:30`, `2026-W53`, `#00aaff`, or "" to clear),
 * which it checks against the type and answers with the page's `input` and `change`.
 */
object ValuePicker {
    fun show(context: Context, json: String, onPick: (String) -> Unit, onCancel: () -> Unit) {
        val req = try {
            JSONObject(json)
        } catch (_: Exception) {
            onCancel()
            return
        }
        val type = req.optString("type")
        val value = req.optString("value")
        var answered = false
        val pick: (String) -> Unit = { answered = true; onPick(it) }
        val dismissed = { if (!answered) onCancel() }
        when (type) {
            "time" -> showTime(context, value, pick, dismissed)
            "color" -> showColour(context, value, pick, dismissed)
            "date", "month", "week", "datetime-local" -> showDate(context, type, value, req, pick, dismissed)
            else -> onCancel()
        }
    }

    private fun utc(): Calendar = Calendar.getInstance(TimeZone.getTimeZone("UTC"), Locale.ROOT).apply {
        firstDayOfWeek = Calendar.MONDAY
        minimalDaysInFirstWeek = 4 // ISO 8601 weeks
    }

    /** The y-m-d at the start of a date, month, week or datetime-local value, or null. */
    private fun parseDay(type: String, v: String): Calendar? {
        val c = utc()
        val m = when (type) {
            "month" -> Regex("^(\\d{4,})-(\\d{2})$").find(v)?.let { listOf(it.groupValues[1], it.groupValues[2], "01") }
            "week" -> Regex("^(\\d{4,})-W(\\d{2})$").find(v)?.let { w ->
                c.clear()
                c.set(Calendar.YEAR, w.groupValues[1].toInt())
                c.set(Calendar.WEEK_OF_YEAR, w.groupValues[2].toInt())
                c.set(Calendar.DAY_OF_WEEK, Calendar.MONDAY)
                return c
            }
            else -> Regex("^(\\d{4,})-(\\d{2})-(\\d{2})").find(v)?.groupValues?.drop(1)
        } ?: return null
        c.clear()
        c.set(m[0].toInt(), m[1].toInt() - 1, m[2].toInt())
        return c
    }

    private fun showDate(
        context: Context,
        type: String,
        value: String,
        req: JSONObject,
        pick: (String) -> Unit,
        dismissed: () -> Unit,
    ) {
        val start = parseDay(type, value) ?: utc().apply { timeInMillis = System.currentTimeMillis() }
        var handedOn = false
        val dialog = DatePickerDialog(
            context,
            { _, y, mo, d ->
                val day = utc().apply { clear(); set(y, mo, d) }
                when (type) {
                    "month" -> pick(String.format(Locale.ROOT, "%04d-%02d", y, mo + 1))
                    "week" -> {
                        val week = day.get(Calendar.WEEK_OF_YEAR)
                        val weekYear = when {
                            week >= 52 && mo == Calendar.JANUARY -> y - 1
                            week == 1 && mo == Calendar.DECEMBER -> y + 1
                            else -> y
                        }
                        pick(String.format(Locale.ROOT, "%04d-W%02d", weekYear, week))
                    }
                    "datetime-local" -> {
                        // Then the time of day; the field changes once both are picked.
                        handedOn = true
                        val date = String.format(Locale.ROOT, "%04d-%02d-%02d", y, mo + 1, d)
                        showTime(context, value.substringAfter('T', ""), { t -> pick(if (t.isEmpty()) "" else "${date}T$t") }, dismissed)
                    }
                    else -> pick(String.format(Locale.ROOT, "%04d-%02d-%02d", y, mo + 1, d))
                }
            },
            start.get(Calendar.YEAR),
            start.get(Calendar.MONTH),
            start.get(Calendar.DAY_OF_MONTH),
        )
        parseDay(type, req.optString("min"))?.let { dialog.datePicker.minDate = it.timeInMillis }
        parseDay(type, req.optString("max"))?.let { max ->
            if (type == "month") max.set(Calendar.DAY_OF_MONTH, max.getActualMaximum(Calendar.DAY_OF_MONTH))
            if (type == "week") max.add(Calendar.DAY_OF_MONTH, 6)
            dialog.datePicker.maxDate = max.timeInMillis
        }
        dialog.setButton(AlertDialog.BUTTON_NEUTRAL, context.getString(R.string.value_picker_clear)) { _, _ -> pick("") }
        dialog.setOnDismissListener { if (!handedOn) dismissed() }
        dialog.show()
    }

    private fun showTime(context: Context, value: String, pick: (String) -> Unit, dismissed: () -> Unit) {
        val m = Regex("^(\\d{2}):(\\d{2})").find(value)
        val now = Calendar.getInstance()
        val hour = m?.groupValues?.get(1)?.toInt() ?: now.get(Calendar.HOUR_OF_DAY)
        val minute = m?.groupValues?.get(2)?.toInt() ?: now.get(Calendar.MINUTE)
        val dialog = TimePickerDialog(
            context,
            { _, h, mi -> pick(String.format(Locale.ROOT, "%02d:%02d", h, mi)) },
            hour,
            minute,
            android.text.format.DateFormat.is24HourFormat(context),
        )
        dialog.setButton(AlertDialog.BUTTON_NEUTRAL, context.getString(R.string.value_picker_clear)) { _, _ -> pick("") }
        dialog.setOnDismissListener { dismissed() }
        dialog.show()
    }

    private val SWATCHES = intArrayOf(
        0x000000, 0x5f6368, 0x9aa0a6, 0xffffff, 0xd93025, 0xe8710a, 0xf9ab00, 0x188038,
        0x12b5cb, 0x1a73e8, 0x9334e6, 0xe52592, 0x7f0000, 0x7f4f00, 0x006400, 0x00007f,
    )

    private fun showColour(context: Context, value: String, pick: (String) -> Unit, dismissed: () -> Unit) {
        val density = context.resources.displayMetrics.density
        val pad = (16 * density).toInt()
        val size = (40 * density).toInt()
        val preview = View(context)
        val previewShape = GradientDrawable().apply { cornerRadius = 8 * density }
        preview.background = previewShape
        val hex = EditText(context).apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            hint = context.getString(R.string.value_picker_colour_hint)
            setText(value.ifEmpty { "#000000" })
        }
        fun refresh() {
            val c = runCatching { Color.parseColor(hex.text.toString().trim()) }.getOrNull()
            previewShape.setColor(c ?: Color.TRANSPARENT)
        }
        hex.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) = Unit
            override fun onTextChanged(s: CharSequence?, a: Int, b: Int, c: Int) = Unit
            override fun afterTextChanged(s: Editable?) = refresh()
        })
        val grid = GridLayout(context).apply { columnCount = 8 }
        for (rgb in SWATCHES) {
            val swatch = View(context)
            swatch.background = GradientDrawable().apply {
                setColor(Color.rgb(rgb shr 16 and 0xff, rgb shr 8 and 0xff, rgb and 0xff))
                cornerRadius = size / 2f
                setStroke((1 * density).toInt(), Color.GRAY)
            }
            swatch.setOnClickListener { hex.setText(String.format(Locale.ROOT, "#%06x", rgb)) }
            grid.addView(swatch, GridLayout.LayoutParams().apply {
                width = size
                height = size
                setMargins(pad / 4, pad / 4, pad / 4, pad / 4)
            })
        }
        val body = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, pad, pad, 0)
            addView(preview, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, size))
            addView(hex)
            addView(grid)
        }
        refresh()
        AlertDialog.Builder(context)
            .setView(body)
            .setPositiveButton(android.R.string.ok) { _, _ -> pick(hex.text.toString().trim().lowercase(Locale.ROOT)) }
            .setNegativeButton(android.R.string.cancel, null)
            .setOnDismissListener { dismissed() }
            .show()
    }
}
