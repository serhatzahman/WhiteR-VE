package com.whiterve.android.ui.console

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Path
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.ViewConfiguration
import androidx.core.graphics.withTranslation
import kotlin.math.abs
import kotlin.math.hypot

/**
 * Shows a remote screen and turns fingers into a mouse. A tap clicks, a long press is the right
 * button, and a long press that moves drags something. Two fingers zoom, or turn the wheel. One
 * finger moves the picture or, as on a touchpad, the pointer.
 */
@SuppressLint("ViewConstructor")
class PicturePad(context: Context, private val screen: PictureSession) : ConsoleView(context, screen) {
    private val viewport = Viewport()
    private val matrix = Matrix()
    private val paint = Paint(Paint.FILTER_BITMAP_FLAG)
    private val density = resources.displayMetrics.density
    private val slop = ViewConfiguration.get(context).scaledTouchSlop

    /** Where the pointer of the touchpad is, in pixels of the screen. */
    private var pointerX = -1f
    private var pointerY = -1f

    var isTouchpad = false
        set(value) {
            field = value
            invalidate()
        }

    private enum class Gesture { NONE, PRESSED, MOVING, HELD, DRAGGING, TWO_FINGERS }

    private var gesture = Gesture.NONE
    private var startX = 0f
    private var startY = 0f
    private var lastX = 0f
    private var lastY = 0f
    private var wheel = 0f

    private val holding = Runnable {
        if (gesture == Gesture.PRESSED) {
            gesture = Gesture.HELD
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        }
    }

    /** The picture has changed. */
    fun update() {
        val picture = screen.picture ?: return
        viewport.setScreen(picture.width, picture.height)
        if (pointerX < 0) {
            pointerX = picture.width / 2f
            pointerY = picture.height / 2f
        }
        invalidate()
    }

    override fun onSizeChanged(width: Int, height: Int, oldWidth: Int, oldHeight: Int) =
        viewport.setView(width, height)

    override fun onDraw(canvas: Canvas) {
        canvas.drawColor(Color.BLACK)
        val picture = screen.picture ?: return
        matrix.setScale(viewport.scale, viewport.scale)
        matrix.postTranslate(viewport.left, viewport.top)
        canvas.drawBitmap(picture, matrix, paint)
        if (isTouchpad) drawPointer(canvas)
    }

    private val arrow = Path().apply {
        moveTo(0f, 0f)
        lineTo(0f, 16f)
        lineTo(4.2f, 12.2f)
        lineTo(7f, 18.5f)
        lineTo(9.6f, 17.3f)
        lineTo(6.9f, 11.2f)
        lineTo(12f, 11.2f)
        close()
    }
    private val arrowFill = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE }
    private val arrowEdge = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.BLACK
        style = Paint.Style.STROKE
        strokeWidth = 1.2f
    }

    private fun drawPointer(canvas: Canvas) {
        canvas.withTranslation(viewport.left + pointerX * viewport.scale, viewport.top + pointerY * viewport.scale) {
            scale(this@PicturePad.density, this@PicturePad.density)
            drawPath(arrow, arrowFill)
            drawPath(arrow, arrowEdge)
        }
    }

    private val zoom = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScale(detector: ScaleGestureDetector): Boolean {
            viewport.zoom(detector.scaleFactor, detector.focusX, detector.focusY)
            invalidate()
            return true
        }
    }).apply { isQuickScaleEnabled = false }

    /** Where a click goes. */
    private fun target(x: Float, y: Float) =
        if (isTouchpad) pointerX.toInt() to pointerY.toInt() else viewport.toScreen(x, y)

    private fun movePointer(x: Float, y: Float) {
        val picture = screen.picture ?: return
        pointerX = (pointerX + x / viewport.scale).coerceIn(0f, picture.width - 1f)
        pointerY = (pointerY + y / viewport.scale).coerceIn(0f, picture.height - 1f)
        viewport.reveal(pointerX, pointerY)
        invalidate()
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (event.isFromSource(InputDevice.SOURCE_MOUSE)) return onMouse(event)
        zoom.onTouchEvent(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                gesture = Gesture.PRESSED
                startX = event.x
                startY = event.y
                remember(event)
                requestFocus()
                postDelayed(holding, ViewConfiguration.getLongPressTimeout().toLong())
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (gesture == Gesture.DRAGGING) release(event)
                gesture = Gesture.TWO_FINGERS
                wheel = 0f
                remember(event)
            }
            MotionEvent.ACTION_MOVE -> onMove(event)
            MotionEvent.ACTION_POINTER_UP -> remember(event, leaving = event.actionIndex)
            MotionEvent.ACTION_UP -> {
                removeCallbacks(holding)
                val (x, y) = target(event.x, event.y)
                when (gesture) {
                    Gesture.PRESSED -> screen.click(x, y)
                    Gesture.HELD -> screen.click(x, y, right = true)
                    Gesture.DRAGGING -> release(event)
                    else -> {}
                }
                gesture = Gesture.NONE
            }
            MotionEvent.ACTION_CANCEL -> {
                removeCallbacks(holding)
                if (gesture == Gesture.DRAGGING) release(event)
                gesture = Gesture.NONE
            }
        }
        return true
    }

    private fun release(event: MotionEvent) {
        val (x, y) = target(event.x, event.y)
        screen.point(x, y)
    }

    /** The middle of all fingers. */
    private fun remember(event: MotionEvent, leaving: Int = -1) {
        val fingers = (0 until event.pointerCount).filter { it != leaving }
        lastX = fingers.map(event::getX).average().toFloat()
        lastY = fingers.map(event::getY).average().toFloat()
    }

    private fun onMove(event: MotionEvent) {
        val (oldX, oldY) = lastX to lastY
        val isFar = hypot(event.x - startX, event.y - startY) > slop
        if (gesture == Gesture.PRESSED && isFar) {
            removeCallbacks(holding)
            gesture = Gesture.MOVING
        }
        if (gesture == Gesture.HELD && isFar) {
            gesture = Gesture.DRAGGING
            val (x, y) = target(startX, startY)
            screen.point(x, y)
            screen.point(x, y, left = true)
        }
        if (gesture == Gesture.PRESSED || gesture == Gesture.HELD) return
        remember(event)
        val (movedX, movedY) = lastX - oldX to lastY - oldY
        when (gesture) {
            Gesture.MOVING -> if (isTouchpad) {
                movePointer(movedX, movedY)
                screen.point(pointerX.toInt(), pointerY.toInt())
            } else {
                viewport.move(movedX, movedY)
                invalidate()
            }
            Gesture.DRAGGING -> {
                if (isTouchpad) movePointer(movedX, movedY)
                val (x, y) = target(event.x, event.y)
                screen.point(x, y, left = true)
            }
            Gesture.TWO_FINGERS -> if (viewport.isZoomed && !isTouchpad) {
                viewport.move(movedX, movedY)
                invalidate()
            } else if (!zoom.isInProgress || abs(zoom.scaleFactor - 1) < 0.005f) {
                turnWheel(movedY)
            }
            else -> {}
        }
    }

    private fun turnWheel(moved: Float) {
        wheel += moved
        val step = 24 * density
        val steps = (wheel / step).toInt()
        if (steps != 0) {
            wheel -= steps * step
            screen.wheel(steps)
        }
    }

    /** A real mouse has real buttons. */
    private fun onMouse(event: MotionEvent): Boolean {
        val (x, y) = viewport.toScreen(event.x, event.y)
        if (event.actionMasked == MotionEvent.ACTION_DOWN) requestFocus()
        screen.point(
            x,
            y,
            left = event.isButtonPressed(MotionEvent.BUTTON_PRIMARY),
            right = event.isButtonPressed(MotionEvent.BUTTON_SECONDARY),
        )
        return true
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (!event.isFromSource(InputDevice.SOURCE_MOUSE)) return super.onGenericMotionEvent(event)
        if (event.actionMasked == MotionEvent.ACTION_SCROLL) {
            screen.wheel(event.getAxisValue(MotionEvent.AXIS_VSCROLL).toInt())
            return true
        }
        return onMouse(event)
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(holding)
        super.onDetachedFromWindow()
    }
}
