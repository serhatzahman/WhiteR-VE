package com.whiterve.android.ui.topology

import com.whiterve.android.bridge.Host
import com.whiterve.android.bridge.NetworkItem
import com.whiterve.android.bridge.NetworkLink
import com.whiterve.android.bridge.Publication
import com.whiterve.android.bridge.Tailnet
import com.whiterve.android.bridge.TunnelItem
import com.whiterve.android.bridge.WorkloadItem
import java.io.Serializable

/** Where the network cards of a workload lead to. */
sealed interface Link : Serializable {
    data class Network(val name: String) : Link

    /** It uses the network of the host, but others cannot see it. */
    data object Host : Link {
        private fun readResolve(): Any = Host
    }

    data object Nowhere : Link {
        private fun readResolve(): Any = Nowhere
    }
}

/** Something on the map that can be chosen. */
sealed interface Key : Serializable {
    data class Workload(val vmid: Int) : Key
    data class Network(val name: String) : Key
    data class Host(val name: String) : Key

    /** The workloads of a host that share a network. */
    data class Lane(val host: String, val link: Link) : Key

    /** A network card, or what connects a network with other hosts. */
    data class Card(val name: String) : Key

    /** A VPN. */
    data class Way(val name: String) : Key
}

val WorkloadItem.key get() = Key.Workload(vmid.toInt())

/** All networks of a workload. It is shown beside the first one. */
val WorkloadItem.links: List<Link>
    get() = networks.map(Link::Network).ifEmpty { listOf(if (usesHostNetwork) Link.Host else Link.Nowhere) }

/** What is known about a network, which is nothing for a bridge that was made without the cluster. */
class NetworkSpot(val name: String, val about: NetworkItem?) {
    val isBroken get() = about?.active == false
}

class HostSpot(val known: Host, val lanes: List<Pair<Link, List<WorkloadItem>>>)

class CardSpot(val name: String, val isTunnel: Boolean, val networks: List<String>)

class WaySpot(
    val name: String,
    val kind: String,
    val isActive: Boolean,
    val address: String?,
    val devices: Int,
    val problem: String?,
    val host: String,
)

/** What is on the map, and what is connected to what. */
class Survey(
    workloads: List<WorkloadItem>,
    networks: List<NetworkItem>,
    hosts: List<Host>,
    tunnels: List<TunnelItem>,
    tailnet: Tailnet?,
    publications: List<Publication>,
    /** The host that answers, if it is known. */
    own: String?,
) {
    val all = workloads.sortedBy { it.vmid }
    val networks: List<NetworkSpot>
    val hosts: List<HostSpot>
    val cards: List<CardSpot>
    val ways: List<WaySpot>
    val published = publications.groupBy({ it.vmid }, { it.address })

    init {
        val first = own ?: hosts.singleOrNull()?.name.orEmpty()
        val known = networks.map { NetworkSpot(it.name, it) }
        val names = known.map { it.name }.toSet()
        val others = all.flatMap { it.networks }.distinct().filter { it !in names }
        this.networks = known + others.map { NetworkSpot(it, null) }
        val links = this.networks.map { Link.Network(it.name) } + Link.Host + Link.Nowhere
        this.hosts = hosts.sortedBy { it.name != first }.map { host ->
            val here = all.filter { it.host == host.name }.groupBy { it.links.first() }
            HostSpot(host, links.mapNotNull { link -> here[link]?.let { link to it } })
        }
        cards = networks.mapNotNull { network ->
            when (val link = network.link) {
                is NetworkLink.Uplink -> (link.card to false) to network.name
                is NetworkLink.Vlan -> (link.card to false) to network.name
                is NetworkLink.Vxlan -> ("VXLAN" to true) to network.name
                is NetworkLink.Internal -> null
            }
        }.groupBy({ it.first }, { it.second }).map { (card, all) -> CardSpot(card.first, card.second, all) }
        ways = tunnels.map {
            WaySpot(it.name, "WireGuard", it.active, it.address, it.peers.size, it.error, it.host ?: first)
        } + listOfNotNull(tailnet).map {
            val isActive = it.state == "Running"
            WaySpot("Tailscale", it.name ?: "VPN", isActive, it.addresses.firstOrNull(), it.peersTotal.toInt(), it.warnings.firstOrNull(), first)
        }
    }

    /** Everything on the way of what is `key`. */
    fun reach(key: Key): Set<Key> = buildSet {
        add(key)
        when (key) {
            is Key.Workload -> all.find { it.key == key }?.let { reach(it) }
            is Key.Network -> reachWithWorkloads(key.name)
            is Key.Card -> cards.find { it.name == key.name }?.networks.orEmpty().forEach { reachWithWorkloads(it) }
            is Key.Host -> {
                all.filter { it.host == key.name }.forEach { reach(it) }
                ways.filter { it.host == key.name }.forEach { add(Key.Way(it.name)) }
            }
            is Key.Way -> ways.find { it.name == key.name }?.let { add(Key.Host(it.host)) }
            is Key.Lane -> {}
        }
    }

    private fun MutableSet<Key>.reachNetwork(name: String) {
        add(Key.Network(name))
        cards.filter { name in it.networks }.forEach { add(Key.Card(it.name)) }
    }

    private fun MutableSet<Key>.reachWithWorkloads(name: String) {
        reachNetwork(name)
        all.filter { name in it.networks }.forEach {
            add(it.key)
            add(Key.Host(it.host))
            // It may be shown beside another network.
            add(Key.Lane(it.host, it.links.first()))
        }
    }

    private fun MutableSet<Key>.reach(workload: WorkloadItem) {
        add(workload.key)
        add(Key.Host(workload.host))
        workload.links.forEach { link ->
            if (link is Link.Network) reachNetwork(link.name)
            add(Key.Lane(workload.host, link))
        }
    }

    /** What is found, together with its way. */
    fun matching(search: String, addressesOf: (WorkloadItem) -> List<String>): Set<Key> {
        val text = search.trim()
        fun has(it: String?) = it?.contains(text, ignoreCase = true) == true
        val found = all.filter { one ->
            has(one.name) || has(one.vmid.toString()) || has(one.project) || addressesOf(one).any(::has)
        }.map { it.key } +
            networks.filter { has(it.name) || has(it.about?.address) }.map { Key.Network(it.name) } +
            hosts.filter { has(it.known.name) }.map { Key.Host(it.known.name) }
        return found.flatMap { reach(it) }.toSet()
    }

    fun has(key: Key): Boolean = when (key) {
        is Key.Workload -> all.any { it.key == key }
        is Key.Network -> networks.any { it.name == key.name }
        is Key.Host -> hosts.any { it.known.name == key.name }
        is Key.Card -> cards.any { it.name == key.name }
        is Key.Way -> ways.any { it.name == key.name }
        is Key.Lane -> false
    }
}
