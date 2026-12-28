package com.whiterve.android

import com.whiterve.android.ui.areTags
import com.whiterve.android.ui.readTags
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class LabelsTest {
    @Test
    fun `commas and lines separate tags`() {
        assertEquals(listOf("ev", "iş yeri", "test"), readTags(" ev, iş yeri,,\ntest , ev"))
        assertEquals(emptyList<String>(), readTags(" , "))
    }

    @Test
    fun `the rules are those of the server`() {
        assertTrue(areTags(listOf("ev", "iş yeri", "a.b_c-1")))
        assertTrue(areTags(emptyList()))
        assertTrue(areTags(List(16) { "tag-$it" }))
        assertFalse(areTags(List(17) { "tag-$it" }))
        assertFalse(areTags(listOf("-ev")))
        assertFalse(areTags(listOf("ev!")))
        assertFalse(areTags(listOf("a".repeat(33))))
    }
}
