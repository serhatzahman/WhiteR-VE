package com.whiterve.android

import com.whiterve.android.ui.console.ComposingText
import com.whiterve.android.ui.console.ComposingText.Difference
import com.whiterve.android.ui.console.Viewport
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ConsoleTest {
    @Test
    fun `only the difference is typed`() {
        val text = ComposingText()
        assertEquals(Difference(0, "h"), text.change("h"))
        assertEquals(Difference(0, "ell"), text.change("hell"))
        assertEquals(Difference(3, "ola"), text.change("hola"))
        text.finish()
        assertEquals(Difference(0, "hola"), text.change("hola"))
    }

    @Test
    fun `characters of two units are deleted as one`() {
        val text = ComposingText()
        text.change("a\uD834\uDD1E")
        assertEquals(Difference(1, ""), text.change("a"))
    }

    private fun viewport() = Viewport().apply {
        setView(1000, 1000)
        setScreen(2000, 1000)
    }

    @Test
    fun `a screen is shown whole and in the middle`() {
        val viewport = viewport()
        assertEquals(0.5f, viewport.scale)
        assertEquals(0f to 250f, viewport.left to viewport.top)
        assertFalse(viewport.isZoomed)
        assertEquals(0 to 0, viewport.toScreen(0f, 0f))
        assertEquals(1000 to 500, viewport.toScreen(500f, 500f))
        assertEquals(1999 to 999, viewport.toScreen(5000f, 5000f))
    }

    @Test
    fun `what is under the fingers stays there`() {
        val viewport = viewport()
        val before = viewport.toScreen(400f, 500f)
        viewport.zoom(3f, 400f, 500f)
        assertTrue(viewport.isZoomed)
        val after = viewport.toScreen(400f, 500f)
        assertEquals(before.first.toFloat(), after.first.toFloat(), 1f)
        assertEquals(before.second.toFloat(), after.second.toFloat(), 1f)
        // Nothing beside the screen can be seen.
        viewport.move(10_000f, 10_000f)
        assertEquals(0 to 0, viewport.toScreen(0f, 0f))
        viewport.zoom(0.001f, 0f, 0f)
        assertEquals(0.5f, viewport.scale)
    }

    @Test
    fun `the pointer is always visible`() {
        val viewport = viewport()
        viewport.zoom(4f, 0f, 0f)
        viewport.reveal(1900f, 900f)
        val x = viewport.left + 1900 * viewport.scale
        val y = viewport.top + 900 * viewport.scale
        assertTrue("$x $y", x in 0f..1000f && y in 0f..1000f)
    }
}
