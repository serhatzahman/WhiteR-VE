package com.whiterve.android

import com.whiterve.android.ui.findingTexts
import com.whiterve.android.ui.findingUnit
import com.whiterve.android.ui.gapText
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

class CareTest {
    /** The names that the server gives to its findings. */
    private val findings: List<String>
        get() {
            val source = File("../../../crates/whiter-api/src/handlers/checkup.rs").readText().substringBefore("#[cfg(test)]")
            val names = Regex(""""([a-z_]+)"""").findAll(source).map { it.groupValues[1] }
            // The other word in quotes says how the fields are spelled.
            return names.filter { it != "snake_case" }.distinct().toList()
        }

    @Test
    fun `every finding of the server has its texts`() {
        val names = findings
        assertEquals(names.toString(), 20, names.size)
        names.forEach { name ->
            val texts = findingTexts(name)
            assertNotNull(name, texts)
            assertEquals(name, 2, setOfNotNull(texts?.first, texts?.second).size)
        }
        assertNull(findingTexts("something_new"))
    }

    @Test
    fun `values say what they count`() {
        assertEquals(R.string.checkup_value_days, findingUnit("pool_checked"))
        assertEquals(R.string.checkup_value_workloads, findingUnit("backup_recent"))
        assertNull(findingUnit("update"))
    }

    @Test
    fun `every gap of a backup has a text`() {
        val gaps = listOf("no_backup", "stale", "last_failed", "same_host", "single_copy", "no_offsite", "not_locked", "not_tested")
        assertEquals(gaps.size, gaps.mapNotNull(::gapText).toSet().size)
        assertNull(gapText("something_new"))
    }
}
