package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.NetworkItem
import com.whiterve.android.bridge.TunnelItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

/** A tunnel without a handshake for longer than this is not connected. */
private const val HANDSHAKE_SECONDS = 180

@Composable
fun NetworkTab(model: AppModel, session: Session) = Refreshed(session, Topic.NETWORK) {
    item(key = "head") {
        PageHead(stringResource(R.string.network)) {
            Secondary(stringResource(R.string.topology), icon = R.drawable.ic_waypoints) {
                model.menu = MenuPage.TOPOLOGY
                model.tab = Tab.MENU
            }
        }
    }
    item(key = "networks") { NetworksCard(session) }
    item(key = "tunnels") { TunnelsCard(model, session) }
    item(key = "tailnet") { TailnetCard(model, session) }
}

/** The networks of WhiteR VE, with the addresses they have given out. */
@Composable
private fun NetworksCard(session: Session) = Card(title = stringResource(R.string.networks)) {
    Trouble(session.networks.problem)
    val networks = session.networks.value
    if (networks == null) {
        if (session.networks.problem == null) Muted(stringResource(R.string.loading))
        return@Card
    }
    if (networks.isEmpty()) Muted(stringResource(R.string.networks_empty))
    networks.forEachIndexed { index, network ->
        if (index > 0) Line()
        NetworkEntry(network)
    }
}

@Composable
private fun NetworkEntry(network: NetworkItem) {
    var isOpen by rememberSaveable(network.name) { mutableStateOf(false) }
    val facts = listOfNotNull(network.address, describe(network.link))
    val about = listOf(facts.joinToString(" \u00B7 "), network.description).filter { it.isNotBlank() }
    Entry(
        network.name,
        detail = about.joinToString("\n"),
        left = { Symbol(R.drawable.ic_network) },
    ) {
        val text = stringResource(if (network.active) R.string.active else R.string.inactive)
        Condition(text, if (network.active) WhiteR.colors.ok else WhiteR.colors.err)
    }
    Trouble(network.error)
    val badges = network.badges
    if (badges.isNotEmpty() || network.leases.isNotEmpty()) {
        Row(
            Modifier.fillMaxWidth().padding(start = 32.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            badges.forEach { Badge(it) }
            if (network.leases.isNotEmpty()) {
                Spacer(Modifier.weight(1f))
                val icon = if (isOpen) R.drawable.ic_chevron_up else R.drawable.ic_chevron_down
                Quiet(stringResource(R.string.leases, network.leases.size), icon) { isOpen = !isOpen }
            }
        }
    }
    if (isOpen) {
        network.leases.forEach { lease ->
            Row(Modifier.fillMaxWidth().padding(start = 32.dp, bottom = 8.dp), Arrangement.spacedBy(12.dp)) {
                Text("${lease.name}.internal", Modifier.weight(1f), style = MaterialTheme.typography.bodyMedium)
                Text(lease.address, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

@Composable
private fun TunnelsCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.tunnels)) {
    Trouble(session.tunnels.problem)
    val tunnels = session.tunnels.value ?: return@Card
    if (tunnels.isEmpty()) Muted(stringResource(R.string.tunnels_empty))
    var joining by rememberSaveable { mutableStateOf<String?>(null) }
    val own = remember(session.saved) { model.vault.tunnel(session.saved.name) }
    tunnels.forEachIndexed { index, tunnel ->
        if (index > 0) Line()
        TunnelEntry(tunnel)
        when {
            own != null && tunnel.publicKey in own ->
                Remark(stringResource(R.string.tunnel_joined), WhiteR.colors.ok, Modifier.padding(start = 32.dp, bottom = 8.dp))
            session.isAdmin -> Secondary(
                stringResource(R.string.tunnel_join),
                Modifier.padding(start = 32.dp, bottom = 4.dp),
                R.drawable.ic_shield_check,
            ) { joining = tunnel.name }
        }
    }
    tunnels.find { it.name == joining }?.let { JoinTunnelQuestion(model, session, it) { joining = null } }
}

@Composable
private fun TunnelEntry(tunnel: TunnelItem) {
    val now = System.currentTimeMillis() / 1000
    val connected = tunnel.peers.count { peer -> (peer.lastHandshake?.toLong() ?: 0) > now - HANDSHAKE_SECONDS }
    val facts = listOfNotNull(tunnel.address, tunnel.host).joinToString(" \u00B7 ")
    Entry(
        tunnel.name,
        detail = "$facts\n${stringResource(R.string.tunnel_peers, connected, tunnel.peers.size)}",
        left = { Symbol(R.drawable.ic_shield) },
    ) {
        val text = stringResource(if (tunnel.active) R.string.active else R.string.inactive)
        Condition(text, if (tunnel.active) WhiteR.colors.ok else WhiteR.colors.err)
    }
    Trouble(tunnel.error)
}

@Composable
private fun TailnetCard(model: AppModel, session: Session) {
    var isJoining by rememberSaveable { mutableStateOf(false) }
    var isLeaving by rememberSaveable { mutableStateOf(false) }
    val tailnet = session.tailnet.value
    val isConnected = tailnet?.state == TAILNET_RUNNING
    val join = stringResource(R.string.tailnet_join)
    val leave = stringResource(R.string.tailnet_leave)
    Card(
        title = stringResource(R.string.tailnet_title),
        right = {
            if (tailnet == null) return@Card
            val text = if (isConnected) R.string.tailnet_connected else R.string.tailnet_disconnected
            Condition(stringResource(text), if (isConnected) WhiteR.colors.ok else WhiteR.colors.muted)
            if (session.isAdmin && isConnected) {
                val more = "${stringResource(R.string.more)}: ${stringResource(R.string.tailnet_title)}"
                val choices = listOf(Choice(join, R.drawable.ic_settings) { isJoining = true })
                More(more, listOf(choices, listOf(Choice(leave, R.drawable.ic_log_out, true) { isLeaving = true })), Modifier.slim())
            }
        },
    ) {
        Trouble(session.tailnet.problem)
        if (tailnet == null) return@Card
        tailnet.dnsName?.let { Fact(stringResource(R.string.name), it) }
        if (tailnet.addresses.isNotEmpty()) Fact(stringResource(R.string.address), tailnet.addresses.joinToString("\n"))
        if (isConnected) {
            Fact(stringResource(R.string.devices), stringResource(R.string.tailnet_members, tailnet.peersOnline.toInt(), tailnet.peersTotal.toInt()))
        }
        tailnet.warnings.forEach { Trouble(it) }
        if (session.isAdmin && !isConnected) Secondary(join, icon = R.drawable.ic_settings) { isJoining = true }
    }
    if (isJoining) JoinQuestion(model, session) { isJoining = false }
    if (isLeaving) {
        val confirm = rememberConfirmation()
        val title = stringResource(R.string.job_tailnet_leave)
        Question(title, leave, { isLeaving = false }, isDangerous = true, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.LeaveTailnet(null), setOf(Topic.TAILNET))
                isLeaving = false
            }
        }) { Text(stringResource(R.string.tailnet_leave_note), style = MaterialTheme.typography.bodyMedium) }
    }
}

@Composable
private fun JoinQuestion(model: AppModel, session: Session, onClose: () -> Unit) {
    var key by remember { mutableStateOf("") }
    var server by rememberSaveable { mutableStateOf("") }
    val title = stringResource(R.string.job_tailnet_join)
    Question(title, stringResource(R.string.tailnet_join), onClose, onConfirm = {
        val action = Action.JoinTailnet(null, key.trim().ifEmpty { null }, server.trim().ifEmpty { null })
        model.run(session, title, action, setOf(Topic.TAILNET))
        onClose()
    }) {
        Field(
            stringResource(R.string.tailscale_key),
            key,
            placeholder = "tskey-auth-...",
            keyboard = KeyboardType.Password,
        ) { key = it }
        Field(
            stringResource(R.string.login_server),
            server,
            hint = stringResource(R.string.login_server_hint),
            placeholder = "https://headscale.example.com",
            keyboard = KeyboardType.Uri,
            isLast = true,
        ) { server = it }
    }
}
