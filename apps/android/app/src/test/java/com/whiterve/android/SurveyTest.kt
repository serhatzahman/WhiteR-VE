package com.whiterve.android

import com.whiterve.android.bridge.Host
import com.whiterve.android.bridge.Kind
import com.whiterve.android.bridge.NetworkItem
import com.whiterve.android.bridge.NetworkLink
import com.whiterve.android.bridge.Publication
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.TunnelItem
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.ui.topology.Key
import com.whiterve.android.ui.topology.Link
import com.whiterve.android.ui.topology.Survey
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SurveyTest {
    private fun workload(vmid: Int, name: String, host: String, networks: List<String>, usesHost: Boolean = false) = WorkloadItem(
        id = "id-$vmid",
        vmid = vmid.toUInt(),
        name = name,
        project = "web-team",
        kind = Kind.VM,
        status = Status.RUNNING,
        host = host,
        vcpus = 2u,
        memory = 0u,
        address = null,
        tags = emptyList(),
        notes = "",
        tailnetName = null,
        hasVtpm = false,
        isTemplate = false,
        disks = emptyList(),
        networks = networks,
        usesHostNetwork = usesHost,
        compose = null,
    )

    private fun host(name: String) = Host(name, true, false, false, false, 0f, 0u, 0u, 0f, 100u, null)

    private fun network(name: String, link: NetworkLink) =
        NetworkItem(name, "", null, link, "10.10.0.1/24", false, false, false, emptyList(), true, null)

    private val survey = Survey(
        listOf(
            workload(111, "alone", "pve-02", emptyList()),
            workload(100, "web-01", "pve-01", listOf("vmbr0")),
            workload(101, "db-primary", "pve-01", listOf("vmbr0", "vmbr1")),
            workload(110, "stack", "pve-02", emptyList(), usesHost = true),
            workload(112, "old", "pve-02", listOf("br-old")),
        ),
        listOf(
            network("vmbr0", NetworkLink.Vlan("eno1", 20u)),
            network("vmbr1", NetworkLink.Internal),
            network("vx100", NetworkLink.Vxlan(100u)),
        ),
        listOf(host("pve-02"), host("pve-01")),
        listOf(TunnelItem("wg0", null, "10.99.0.1/24", 51820u, "key", true, null, emptyList())),
        null,
        listOf(Publication(100u, "web.example.com"), Publication(100u, "www.example.com")),
        "pve-01",
    )

    @Test
    fun `everything has its place`() {
        assertEquals(listOf("pve-01", "pve-02"), survey.hosts.map { it.known.name })
        assertEquals(listOf(listOf(100u, 101u)), survey.hosts[0].lanes.map { (_, all) -> all.map { it.vmid } })
        assertEquals(listOf(Link.Network("br-old"), Link.Host, Link.Nowhere), survey.hosts[1].lanes.map { it.first })
        assertEquals(listOf("vmbr0", "vmbr1", "vx100", "br-old"), survey.networks.map { it.name })
        assertEquals(listOf("eno1" to false, "VXLAN" to true), survey.cards.map { it.name to it.isTunnel })
        assertEquals("pve-01", survey.ways.single().host)
        assertEquals(listOf("web.example.com", "www.example.com"), survey.published[100u])
    }

    @Test
    fun `a choice reaches everything on its way`() {
        val lane = Key.Lane("pve-01", Link.Network("vmbr0"))
        val web = setOf(Key.Workload(100), Key.Network("vmbr0"), Key.Card("eno1"), Key.Host("pve-01"), lane)
        assertEquals(web, survey.reach(Key.Workload(100)))
        assertEquals(web + Key.Workload(101), survey.reach(Key.Card("eno1")))
        // It is shown beside its first network.
        assertTrue(lane in survey.reach(Key.Network("vmbr1")))
        assertFalse(Key.Workload(100) in survey.reach(Key.Network("vmbr1")))
        // The VPN ends at its host.
        assertEquals(setOf(Key.Way("wg0"), Key.Host("pve-01")), survey.reach(Key.Way("wg0")))
        assertTrue(Key.Way("wg0") in survey.reach(Key.Host("pve-01")))
    }

    @Test
    fun `a search finds names and addresses`() {
        assertTrue(Key.Workload(101) in survey.matching("DB-prim") { emptyList() })
        assertTrue(Key.Workload(110) in survey.matching("10.77") { if (it.vmid == 110u) listOf("10.77.0.4") else emptyList() })
        assertTrue(survey.matching("nothing like this") { emptyList() }.isEmpty())
        assertTrue(survey.has(Key.Host("pve-02")))
        assertFalse(survey.has(Key.Workload(1)))
    }
}
