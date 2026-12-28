package com.whiterve.android

import com.whiterve.android.bridge.Past
import com.whiterve.android.bridge.PastPoint
import com.whiterve.android.ui.PastMetric
import com.whiterve.android.ui.amount
import com.whiterve.android.ui.isSnapshotName
import com.whiterve.android.ui.partsOf
import com.whiterve.android.ui.perProcessor
import com.whiterve.android.ui.spread
import com.whiterve.android.ui.topOf
import java.util.Locale
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PastTest {
    private fun top(metric: PastMetric, highest: Float) = amount(metric, topOf(metric, highest), Locale.ENGLISH)

    @Test
    fun `scales are round in their unit`() {
        val mib = 1024f * 1024f
        assertEquals("2 GB", top(PastMetric.MEMORY, 1700 * mib))
        assertEquals("200 MB", top(PastMetric.MEMORY, 130 * mib))
        assertEquals("10 KB/s", top(PastMetric.NETWORK, 0f))
        assertEquals("5 MB/s", top(PastMetric.DISK, 3.4e6f))
        assertEquals("10%", top(PastMetric.CPU, 0f))
        assertEquals("100%", top(PastMetric.CPU, 100f))
    }

    @Test
    fun `every step has its place`() {
        fun point(at: Int, cpu: Float) = PastPoint(at.toULong(), cpu, cpu, null, null, null, null, null, null)
        val past = Past(600u, 900u, 60u, listOf(point(600, 1f), point(720, 3f), point(900, 9f)))
        val values = spread(past) { it.cpuPct }
        assertEquals(listOf(1f, null, 3f, null, null), values)
        assertEquals(listOf(listOf(0 to 1f), listOf(2 to 3f)), partsOf(values))
        assertEquals(emptyList<Any>(), partsOf(listOf(null, null)))
    }

    @Test
    fun `a workload is measured by all of its processors`() {
        val point = PastPoint(600u, 300f, 400f, 5f, null, null, null, null, null)
        val past = perProcessor(Past(600u, 660u, 60u, listOf(point)), 4)
        assertEquals(listOf(point.copy(cpuPct = 75f, cpuMaxPct = 100f)), past.points)
    }

    @Test
    fun `names of snapshots are those of the server`() {
        listOf("", "a", "before-update", "20261227-1200").forEach { assertTrue(it, isSnapshotName(it)) }
        listOf("-a", "a-", "A", "a b", "a_b", "x".repeat(33)).forEach { assertFalse(it, isSnapshotName(it)) }
    }
}
