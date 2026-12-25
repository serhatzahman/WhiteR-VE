package com.whiterve.android

import com.whiterve.android.bridge.Role
import com.whiterve.android.data.Accent
import com.whiterve.android.data.Preferences
import com.whiterve.android.data.SavedCluster
import com.whiterve.android.data.SavedDesktop
import com.whiterve.android.data.ThemeMode
import com.whiterve.android.widget.Snapshot
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PreferencesTest {
    private val home = SavedCluster("home", listOf("https://a:8443", "https://b:8443"), "ab12", "ada", Role.OPERATOR, listOf("web"))
    private val desktop = SavedDesktop("id-1", "win.example.ts.net", 3389, "ada", null, "cd34")

    @Test
    fun `everything is read as it was written`() {
        val preferences = Preferences(ThemeMode.LIGHT, Accent.VIOLET, hasTurkishGuests = true, isLocked = true)
            .with(home)
            .with(desktop)
        assertEquals(preferences, Preferences.fromJson(preferences.toJson()))
        assertEquals(Preferences(), Preferences.fromJson(Preferences().toJson()))
    }

    @Test
    fun `unknown or broken values are left out`() {
        assertEquals(Preferences(), Preferences.fromJson("not json"))
        assertEquals(Preferences(), Preferences.fromJson("""{"theme": "NEON", "accent": 7}"""))
    }

    @Test
    fun `a cluster is known once, and the last one is open`() {
        val renewed = home.copy(username = "eve")
        val preferences = Preferences().with(home).with(home.copy(name = "work")).with(renewed)
        assertEquals(listOf("work", "home"), preferences.clusters.map { it.name })
        assertEquals(renewed, preferences.cluster)
        assertNull(preferences.without("home").cluster)
        assertEquals(renewed, preferences.without("work").cluster)
    }

    @Test
    fun `a certificate belongs to an address`() {
        val preferences = Preferences().with(desktop)
        assertEquals("cd34", preferences.certificate(desktop.host, 3389))
        assertNull(preferences.certificate(desktop.host, 3390))
        assertEquals(1, preferences.with(desktop.copy(host = "10.0.0.9")).desktops.size)
    }

    @Test
    fun `the widget keeps what is unknown unknown`() {
        val snapshot = Snapshot("home", 3, 5, 1, 2, cpuPct = null, memoryPct = 41.5f, millis = 1_766_000_000_000)
        assertEquals(snapshot, Snapshot.fromJson(snapshot.toJson()))
        assertNull(Snapshot.fromJson("{}"))
    }
}
