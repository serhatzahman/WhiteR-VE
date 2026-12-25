package com.whiterve.android

import com.whiterve.android.ui.desktopSize
import com.whiterve.android.ui.formatBytes
import com.whiterve.android.ui.formatPercent
import com.whiterve.android.ui.formatTime
import com.whiterve.android.ui.freeNumber
import com.whiterve.android.ui.isHostName
import java.time.ZoneId
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class FormatTest {
    private val turkish = Locale.forLanguageTag("tr")

    @Test
    fun `sizes have the largest unit that fits`() {
        assertEquals("0 B", formatBytes(0, Locale.US))
        assertEquals("1 GB", formatBytes(1L shl 30, Locale.US))
        assertEquals("1.5 KB", formatBytes(1536, Locale.US))
        assertEquals("1,5 KB", formatBytes(1536, turkish))
        assertEquals("213 MB", formatBytes(223_000_000, Locale.US))
    }

    @Test
    fun `the percent sign is where the language has it`() {
        assertEquals("42%", formatPercent(41.6f, Locale.US))
        assertEquals("%42", formatPercent(41.6f, turkish))
    }

    @Test
    fun `times are local`() {
        val time = formatTime("2026-12-25T23:30:00.123456789+00:00", ZoneId.of("Europe/Istanbul"), turkish)
        assertTrue(time, time.startsWith("26 Ara 2026") && time.endsWith("02:30"))
        assertEquals("soon", formatTime("soon"))
    }

    @Test
    fun `names become names of hosts`() {
        listOf("web", "web-01", "A", "9").forEach { assertTrue(it, isHostName(it)) }
        listOf("", "-web", "web-", "web 1", "a.b", "ş", "a".repeat(64)).forEach { assertFalse(it, isHostName(it)) }
    }

    @Test
    fun `free numbers are looked for from the beginning`() {
        assertEquals(100u, freeNumber(emptyList()))
        assertEquals(102u, freeNumber(listOf(101u, 100u, 103u)))
    }

    @Test
    fun `desktops lie on their side and have an even size`() {
        val portrait = desktopSize(1080, 2400, 2.625f)
        assertEquals(portrait, desktopSize(2400, 1080, 2.625f))
        assertTrue(portrait.first > portrait.second)
        for (width in 700..1500 step 7) {
            val (columns, rows) = desktopSize(width, 2400, 2.6f)
            assertTrue("$columns x $rows", columns % 4 == 0 && rows % 2 == 0 && columns in 1024..2560 && rows in 720..1080)
        }
    }
}
