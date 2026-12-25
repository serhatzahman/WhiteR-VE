package com.whiterve.android.ui.console

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import androidx.core.content.res.ResourcesCompat
import com.whiterve.android.R
import com.whiterve.android.bridge.TerminalRun
import com.whiterve.android.bridge.TerminalView
import kotlin.math.ceil

/** Draws the cells of a terminal. */
@SuppressLint("ViewConstructor")
class TerminalPad(context: Context, private val shell: ShellSession) : ConsoleView(context, shell) {
    private val plain = ResourcesCompat.getFont(context, R.font.jetbrainsmono_regular) ?: Typeface.MONOSPACE
    private val strong = ResourcesCompat.getFont(context, R.font.jetbrainsmono_bold) ?: Typeface.MONOSPACE
    private val density = resources.displayMetrics.density
    private val scaledDensity = density * resources.configuration.fontScale
    private val ink = Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = plain }
    private val fill = Paint()

    private var textSize = 12.5f
    private var cellWidth = 1f
    private var cellHeight = 1f
    private var ascent = 0f

    /** Parts of lines that were not scrolled yet. */
    private var scrolled = 0f

    var textColor = 0
    var paperColor = 0
    var cursorColor = 0
    var content: TerminalView? = null
        set(value) {
            field = value
            invalidate()
        }

    init {
        measureCells()
    }

    private fun measureCells() {
        ink.textSize = textSize * scaledDensity
        cellWidth = ink.measureText("0")
        cellHeight = ceil(ink.fontSpacing)
        ascent = -ink.fontMetrics.ascent
    }

    override fun onSizeChanged(width: Int, height: Int, oldWidth: Int, oldHeight: Int) = tellSize()

    private fun tellSize() {
        if (width == 0 || height == 0) return
        val columns = (width / cellWidth).toInt().coerceIn(2, 500)
        val rows = (height / cellHeight).toInt().coerceIn(1, 300)
        shell.resize(columns, rows)
    }

    override fun onDraw(canvas: Canvas) {
        canvas.drawColor(paperColor)
        val content = content ?: return
        content.lines.forEachIndexed { row, line ->
            line.runs.forEach { draw(canvas, row, it) }
        }
        val row = content.cursorRow?.toInt() ?: return
        fill.color = cursorColor
        fill.alpha = if (isFocused) 170 else 80
        val x = content.cursorColumn.toInt() * cellWidth
        canvas.drawRect(x, row * cellHeight, x + cellWidth, (row + 1) * cellHeight, fill)
    }

    private fun draw(canvas: Canvas, row: Int, run: TerminalRun) {
        var letters = run.color?.let(::opaque) ?: textColor
        var behind = run.background?.let(::opaque)
        if (run.inverse) letters = (behind ?: paperColor).also { behind = letters }
        val x = run.column.toInt() * cellWidth
        val y = row * cellHeight
        val right = x + run.cells.toInt() * cellWidth
        behind?.let {
            fill.color = it
            canvas.drawRect(x, y, right, y + cellHeight, fill)
        }
        ink.color = letters
        ink.alpha = if (run.dim) 150 else 255
        ink.typeface = if (run.bold) strong else plain
        ink.textSkewX = if (run.italic) -0.2f else 0f
        ink.isUnderlineText = run.underlined
        canvas.drawText(run.text, x, y + ascent, ink)
    }

    private fun opaque(rgb: UInt) = (rgb or 0xFF000000u).toInt()

    private val gestures = GestureDetector(context, object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(event: MotionEvent) = true

        override fun onSingleTapUp(event: MotionEvent): Boolean {
            performClick()
            return true
        }

        override fun onScroll(down: MotionEvent?, now: MotionEvent, x: Float, y: Float): Boolean {
            scrolled -= y
            val lines = (scrolled / cellHeight).toInt()
            if (lines != 0) {
                scrolled -= lines * cellHeight
                shell.scroll(lines)
            }
            return true
        }
    })

    private val sizes = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScale(detector: ScaleGestureDetector): Boolean {
            textSize = (textSize * detector.scaleFactor).coerceIn(6f, 32f)
            measureCells()
            invalidate()
            return true
        }

        // The shell is told only once.
        override fun onScaleEnd(detector: ScaleGestureDetector) = tellSize()
    })

    // Taps are clicks, which the gestures find.
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        sizes.onTouchEvent(event)
        if (!sizes.isInProgress && event.pointerCount == 1) gestures.onTouchEvent(event)
        return true
    }

    override fun performClick(): Boolean {
        super.performClick()
        showKeyboard()
        return true
    }
}
