package com.whiterve.android.ui.console

/** Which part of a remote screen is visible, and where. */
class Viewport {
    private var viewWidth = 0f
    private var viewHeight = 0f
    private var screenWidth = 0f
    private var screenHeight = 0f

    /** Pixels of the phone for one of the screen. */
    var scale = 1f
        private set
    var left = 0f
        private set
    var top = 0f
        private set

    /** With which everything is visible. */
    private val fitting
        get() = if (screenWidth > 0 && screenHeight > 0 && viewWidth > 0 && viewHeight > 0) {
            minOf(viewWidth / screenWidth, viewHeight / screenHeight)
        } else {
            1f
        }

    val isZoomed get() = scale > fitting * 1.01f

    fun setView(width: Int, height: Int) {
        val wasZoomed = isZoomed
        viewWidth = width.toFloat()
        viewHeight = height.toFloat()
        if (!wasZoomed) scale = fitting
        settle()
    }

    fun setScreen(width: Int, height: Int) {
        if (width.toFloat() == screenWidth && height.toFloat() == screenHeight) return
        screenWidth = width.toFloat()
        screenHeight = height.toFloat()
        scale = fitting
        settle()
    }

    /** What is under the fingers stays there. */
    fun zoom(factor: Float, x: Float, y: Float) {
        val new = (scale * factor).coerceIn(fitting, maxOf(fitting * 8, 4f))
        left = x - (x - left) * new / scale
        top = y - (y - top) * new / scale
        scale = new
        settle()
    }

    fun move(x: Float, y: Float) {
        left += x
        top += y
        settle()
    }

    /** Scrolls until a point of the screen is visible. */
    fun reveal(x: Float, y: Float) {
        val margin = minOf(viewWidth, viewHeight) * 0.15f
        val (shownX, shownY) = left + x * scale to top + y * scale
        if (shownX < margin) left += margin - shownX
        if (shownX > viewWidth - margin) left -= shownX - viewWidth + margin
        if (shownY < margin) top += margin - shownY
        if (shownY > viewHeight - margin) top -= shownY - viewHeight + margin
        settle()
    }

    /** Point of the screen under a finger, which is always on the screen. */
    fun toScreen(x: Float, y: Float): Pair<Int, Int> {
        val screenX = ((x - left) / scale).toInt().coerceIn(0, maxOf(screenWidth.toInt() - 1, 0))
        val screenY = ((y - top) / scale).toInt().coerceIn(0, maxOf(screenHeight.toInt() - 1, 0))
        return screenX to screenY
    }

    /** In the middle if there is more space than needed, and without gaps otherwise. */
    private fun settle() {
        left = settled(left, screenWidth * scale, viewWidth)
        top = settled(top, screenHeight * scale, viewHeight)
    }

    private fun settled(start: Float, size: Float, space: Float) =
        if (size <= space) (space - size) / 2 else start.coerceIn(space - size, 0f)
}
