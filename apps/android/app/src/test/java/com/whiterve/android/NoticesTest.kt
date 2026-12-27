package com.whiterve.android

import com.whiterve.android.bridge.Happening
import com.whiterve.android.bridge.Metric
import com.whiterve.android.bridge.News
import com.whiterve.android.bridge.NoticeItem
import com.whiterve.android.bridge.Urgency
import com.whiterve.android.data.NoticeMode
import com.whiterve.android.data.Preferences
import com.whiterve.android.notices.unheard
import com.whiterve.android.notices.worthTelling
import org.junit.Assert.assertEquals
import org.junit.Test

class NoticesTest {
    private fun notice(id: Int, what: Happening) = NoticeItem(id.toULong(), "2026-12-27T10:00:00Z", Urgency.WARNING, what)

    private fun news(vararg ids: Int) =
        News(ids.last().toULong(), ids.map { notice(it, Happening.HostLost("host-$it")) })

    @Test
    fun `nothing is told twice`() {
        assertEquals(listOf(8, 9), unheard(news(7, 8, 9), 7).map { it.id.toInt() })
        assertEquals(emptyList<NoticeItem>(), unheard(news(7, 8, 9), 9))
        assertEquals(listOf(1, 2), unheard(news(1, 2), 9).map { it.id.toInt() })
    }

    @Test
    fun `good news replaces bad news about the same`() {
        val told = worthTelling(
            listOf(
                notice(1, Happening.HostLost("a")),
                notice(2, Happening.HostLost("b")),
                notice(3, Happening.HostBack("a")),
                notice(4, Happening.Alert("a", Metric.CPU, 95f, 85f)),
                notice(5, Happening.Alert("a", Metric.STORAGE, 95f, 85f)),
                notice(6, Happening.AlertOver("a", Metric.CPU, 40f)),
            ),
        )
        assertEquals(listOf(2, 3, 5, 6), told.map { it.id.toInt() })
        assertEquals(15, worthTelling((1..40).map { notice(it, Happening.Attention("no quorum")) }).size)
    }

    @Test
    fun `every cluster has its own setting`() {
        val preferences = Preferences(notices = mapOf("home" to NoticeMode.ALWAYS, "work" to NoticeMode.SOMETIMES))
        val read = Preferences.fromJson(preferences.toJson())
        assertEquals(preferences, read)
        assertEquals(NoticeMode.OFF, read.without("home").notices("home"))
        assertEquals(NoticeMode.SOMETIMES, read.without("home").notices("work"))
    }
}
