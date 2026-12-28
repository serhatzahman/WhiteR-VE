package com.whiterve.android

import com.whiterve.android.bridge.BatterySource
import com.whiterve.android.bridge.MailSecurity
import com.whiterve.android.ui.batteryRules
import com.whiterve.android.ui.hostOf
import com.whiterve.android.ui.isShareName
import com.whiterve.android.ui.largerSize
import com.whiterve.android.ui.parts
import com.whiterve.android.ui.usualPort
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UpkeepTest {
    private val cable = BatterySource.Usb("usbhid-ups")

    @Test
    fun `the limits of a battery are checked`() {
        val rules = batteryRules(cable, "30", " 5 ", cuts = true)
        assertEquals(5u, rules?.afterMinutes)
        assertEquals(true, rules?.cutOutlets)
        assertNull(batteryRules(cable, "30", "", cuts = false)?.afterMinutes)
        assertNull(batteryRules(cable, "0", "", cuts = false))
        assertNull(batteryRules(cable, "100", "", cuts = false))
        assertNull(batteryRules(cable, "30", "soon", cuts = false))
    }

    @Test
    fun `only a device with a cable can switch its outlets off`() {
        assertNull(batteryRules(BatterySource.Server("", "ups"), "30", "", cuts = false))
        assertEquals(false, batteryRules(BatterySource.Server("nas", "ups"), "30", "", cuts = true)?.cutOutlets)
    }

    @Test
    fun `disks only ever get larger`() {
        val twenty = 20uL * 1024uL * 1024uL * 1024uL
        assertEquals(21u, largerSize(" 21 ", twenty))
        assertNull(largerSize("20", twenty))
        assertNull(largerSize("a lot", twenty))
    }

    @Test
    fun `the host is found in every address`() {
        assertEquals("10.0.0.1", hostOf("https://10.0.0.1:8006"))
        assertEquals("fd00::1", hostOf("https://[fd00::1]:8006/x"))
        assertEquals("pve-01.lan", hostOf("https://pve-01.lan"))
    }

    @Test
    fun `folders have simple names`() {
        listOf("films", "a", "tv-shows_2").forEach { assertTrue(it, isShareName(it)) }
        listOf("", "Films", "2films", "a b", "a".repeat(25)).forEach { assertFalse(it, isShareName(it)) }
    }

    @Test
    fun `people separate addresses in many ways`() {
        assertEquals(listOf("a@example.com", "b@example.com", "c@example.com"), parts("a@example.com, b@example.com;c@example.com\n"))
        assertTrue(parts(" , ").isEmpty())
        assertEquals(587u.toUShort(), usualPort(MailSecurity.START_TLS))
    }
}
