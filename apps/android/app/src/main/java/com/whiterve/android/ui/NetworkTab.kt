package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.AccessToken
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.BackupSet
import com.whiterve.android.bridge.Host
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.TunnelItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

/** A tunnel without a handshake for longer than this is not connected. */
private const val HANDSHAKE_SECONDS = 180

@Composable
fun NetworkTab(model: AppModel, session: Session) = Refreshed(session, Topic.NETWORK) {
    item(key = "tailnet") { TailnetCard(model, session) }
    item(key = "tunnels") { TunnelsCard(model, session) }
    item(key = "networks") { NetworksCard(session) }
    item(key = "mcp") { McpCard(model, session) }
    item(key = "storage-heading") { Heading(stringResource(R.string.storage), R.drawable.ic_hard_drive) }
    item(key = "storage") { StorageCard(session) }
    item(key = "energy") { EnergyCard(session) }
    item(key = "hosts-heading") { Heading(stringResource(R.string.hosts), R.drawable.ic_server) }
    item(key = "hosts") { HostsCard(model, session) }
    if (session.isAdmin) item(key = "hosts-past") { PastCard(session, PastMetric.entries, "hosts") { session.cluster.hostsPast(it) } }
    item(key = "backups-heading") { Heading(stringResource(R.string.backups), R.drawable.ic_database) }
    item(key = "backups") { BackupsCard(model, session) }
    if (session.canOperate) item(key = "rescue") { RescueCard(model, session) }
}

@Composable
private fun CardTitle(text: String, icon: Int, right: @Composable () -> Unit = {}) = Row(
    Modifier.padding(bottom = 8.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(8.dp),
) {
    Picture(icon)
    Text(text, Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
    right()
}

@Composable
private fun TailnetCard(model: AppModel, session: Session) = Card {
    var isJoining by rememberSaveable { mutableStateOf(false) }
    var isLeaving by rememberSaveable { mutableStateOf(false) }
    val tailnet = session.tailnet.value
    val isConnected = tailnet?.state == TAILNET_RUNNING
    CardTitle(stringResource(R.string.tailnet_title), R.drawable.ic_waypoints) {
        if (tailnet != null) {
            val text = if (isConnected) R.string.tailnet_connected else R.string.tailnet_disconnected
            Badge(stringResource(text), if (isConnected) WhiteR.colors.ok else WhiteR.colors.muted)
        }
    }
    Trouble(session.tailnet.problem)
    if (tailnet != null) {
        tailnet.dnsName?.let { Number(it) }
        tailnet.addresses.forEach { Number(it, color = WhiteR.colors.muted, size = 12) }
        if (isConnected) {
            Muted(
                stringResource(R.string.tailnet_members, tailnet.peersOnline.toInt(), tailnet.peersTotal.toInt()),
                Modifier.padding(top = 6.dp),
            )
        }
        tailnet.warnings.forEach { Trouble(it) }
    }
    if (session.isAdmin && tailnet != null) {
        Row(Modifier.padding(top = 10.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Secondary(stringResource(R.string.tailnet_join), icon = R.drawable.ic_settings) { isJoining = true }
            if (isConnected) Secondary(stringResource(R.string.tailnet_leave), icon = R.drawable.ic_log_out) { isLeaving = true }
        }
    }
    if (isJoining) JoinQuestion(model, session) { isJoining = false }
    if (isLeaving) {
        val confirm = rememberConfirmation()
        val title = stringResource(R.string.job_tailnet_leave)
        Question(title, stringResource(R.string.tailnet_leave), { isLeaving = false }, isDangerous = true, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.LeaveTailnet(null), setOf(Topic.TAILNET))
                isLeaving = false
            }
        }) { Text(stringResource(R.string.tailnet_leave_note)) }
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

@Composable
private fun TunnelsCard(model: AppModel, session: Session) = Card {
    CardTitle(stringResource(R.string.tunnels), R.drawable.ic_shield)
    Trouble(session.tunnels.problem)
    val tunnels = session.tunnels.value ?: return@Card
    if (tunnels.isEmpty()) Muted(stringResource(R.string.tunnels_empty))
    val now = System.currentTimeMillis() / 1000
    val own = remember(session.saved) { model.vault.tunnel(session.saved.name) }
    var joining by rememberSaveable { mutableStateOf<String?>(null) }
    tunnels.forEach { tunnel ->
        val connected = tunnel.peers.count { peer -> (peer.lastHandshake?.toLong() ?: 0) > now - HANDSHAKE_SECONDS }
        Entry(
            listOfNotNull(tunnel.name, tunnel.host).joinToString(" - "),
            detail = tunnel.error ?: "${tunnel.address}\n${stringResource(R.string.tunnel_peers, connected, tunnel.peers.size)}",
            left = { Dot(if (tunnel.active) WhiteR.colors.ok else WhiteR.colors.err) },
        ) { if (own != null && tunnel.publicKey in own) Badge(stringResource(R.string.tunnel_joined), WhiteR.colors.ok) }
        if (session.isAdmin && (own == null || tunnel.publicKey !in own)) {
            Secondary(stringResource(R.string.tunnel_join), icon = R.drawable.ic_shield_check) { joining = tunnel.name }
        }
    }
    tunnels.find { it.name == joining }?.let { JoinTunnelQuestion(model, session, it) { joining = null } }
}

/** Who else has access, and what they may not do alone. */
@Composable
private fun McpCard(model: AppModel, session: Session) = Card {
    CardTitle(stringResource(R.string.mcp_title), R.drawable.ic_bot)
    Muted(stringResource(R.string.mcp_note))
    val approvals = session.approvals.value.orEmpty()
    Column(Modifier.padding(top = 10.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        if (approvals.isEmpty()) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Picture(R.drawable.ic_circle_check, tint = WhiteR.colors.ok)
                Muted(stringResource(R.string.mcp_nothing_open))
            }
        }
        approvals.forEach { ApprovalCard(model, session, it) }
        Trouble(session.tokens.problem)
        val tokens = session.tokens.value
        if (tokens != null) {
            val assistants = tokens.filter { it.isMcp }
            if (assistants.isEmpty()) Muted(stringResource(R.string.mcp_empty))
            assistants.forEach { TokenEntry(model, session, it) }
        }
    }
}

@Composable
private fun TokenEntry(model: AppModel, session: Session, token: AccessToken) {
    var isAsking by rememberSaveable(token.id) { mutableStateOf(false) }
    Entry(
        token.name,
        detail = stringResource(R.string.token_until, "${token.username}, ${token.scope}", formatTime(token.expiresUtc)),
        left = { Picture(R.drawable.ic_key_round) },
    ) { Tool(R.drawable.ic_trash_2, stringResource(R.string.token_revoke)) { isAsking = true } }
    if (isAsking) {
        val title = stringResource(R.string.job_revoke, token.name)
        Question(title, stringResource(R.string.token_revoke), { isAsking = false }, isDangerous = true, onConfirm = {
            model.run(session, title, Action.RevokeToken(token.id), setOf(Topic.TOKENS))
            isAsking = false
        }) { Text(stringResource(R.string.token_revoke_note, token.name)) }
    }
}

@Composable
private fun StorageCard(session: Session) = Card {
    Trouble(session.pools.problem)
    val pools = session.pools.value
    if (pools?.isEmpty() == true) Muted(stringResource(R.string.pools_empty))
    pools.orEmpty().forEach { pool ->
        val used = (pool.total.toLong() - pool.free.toLong()).coerceAtLeast(0)
        val share = if (pool.total > 0uL) used.toFloat() / pool.total.toFloat() else 0f
        Entry(pool.name, detail = if (pool.kind == "Directory") stringResource(R.string.pool_directory) else pool.kind, left = { Dot(if (pool.online) WhiteR.colors.ok else WhiteR.colors.err) }) {
            Number("${formatBytes(used)} / ${formatBytes(pool.total.toLong())}", color = WhiteR.colors.secondary, size = 12)
        }
        Meter(share)
    }
    Trouble(session.health.problem)
    session.health.value?.disks.orEmpty().forEach { disk ->
        val left = disk.remainingPct?.let { stringResource(R.string.disk_remaining, it.toInt()) }
        val warmth = disk.temperatureC?.let { "$it \u00B0C" }
        Entry(
            disk.device,
            detail = listOfNotNull(disk.model, formatBytes(disk.capacity.toLong()), left, warmth).joinToString(", "),
        ) {
            val text = if (disk.isFailing) R.string.disk_failing else R.string.disk_healthy
            Badge(stringResource(text), if (disk.isFailing) WhiteR.colors.err else WhiteR.colors.ok)
        }
    }
}

@Composable
private fun EnergyCard(session: Session) = Card {
    CardTitle(stringResource(R.string.energy), R.drawable.ic_leaf)
    Trouble(session.energy.problem)
    val energy = session.energy.value ?: return@Card
    val locale = LocalConfiguration.current.locales[0]
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        @Composable
        fun value(name: Int, value: String) = Column(Modifier.weight(1f)) {
            Muted(stringResource(name))
            Number(value, bold = true, size = 15)
        }
        value(R.string.energy_now, energy.watts?.let { "%.0f W".format(locale, it) } ?: "-")
        value(R.string.energy_month, "%.1f kWh".format(locale, energy.kwh))
        value(R.string.energy_cost, energy.cost?.let { "%.2f %s".format(locale, it, energy.currency.orEmpty()) } ?: "-")
    }
    if (energy.watts == null) Muted(stringResource(R.string.energy_unknown), Modifier.padding(top = 6.dp))
}

/** The networks of WhiteR VE, with the addresses they have given out. */
@Composable
private fun NetworksCard(session: Session) = Card {
    CardTitle(stringResource(R.string.networks), R.drawable.ic_network)
    Trouble(session.networks.problem)
    val networks = session.networks.value ?: return@Card
    if (networks.isEmpty()) Muted(stringResource(R.string.networks_empty))
    networks.forEach { network ->
        val facts = listOfNotNull(network.segment, network.address, network.description.ifBlank { null })
        Entry(
            network.name,
            detail = facts.joinToString(", "),
            left = { Dot(if (network.active) WhiteR.colors.ok else WhiteR.colors.err) },
        ) { if (network.hasDhcp) Badge("DHCP", WhiteR.colors.accent) }
        Trouble(network.error)
        network.leases.forEach { lease ->
            Row(Modifier.fillMaxWidth().padding(start = 18.dp, bottom = 4.dp), Arrangement.SpaceBetween) {
                Muted("${lease.name}.internal", Modifier.weight(1f), lines = 1)
                Number(lease.address, color = WhiteR.colors.secondary, size = 12)
            }
        }
    }
}

@Composable
private fun HostsCard(model: AppModel, session: Session) = Card {
    Trouble(session.state.problem)
    session.hosts.forEach { HostEntry(model, session, it) }
}

@Composable
private fun HostEntry(model: AppModel, session: Session, host: Host) {
    var isAsking by rememberSaveable(host.name) { mutableStateOf(false) }
    val confirm = rememberConfirmation()
    val colors = WhiteR.colors
    val (color, text) = when {
        host.standby -> colors.muted to R.string.host_standby
        !host.online -> colors.err to R.string.host_offline
        host.maintenance -> colors.warn to R.string.host_maintenance
        else -> colors.ok to R.string.host_online
    }
    val title = stringResource(R.string.job_maintenance, host.name)
    val locale = LocalConfiguration.current.locales[0]
    val watts = host.watts?.let { "%.0f W".format(locale, it) }
    val memory = "${formatBytes(host.memoryUsed.toLong())} / ${formatBytes(host.memoryTotal.toLong())}"
    Entry(
        host.name,
        detail = if (host.online) listOfNotNull("CPU ${formatPercent(host.cpuPct)}", memory, watts).joinToString(", ") else null,
        left = { Dot(color) },
    ) {
        Muted(stringResource(text), color = color)
        if (session.isAdmin && host.online) {
            Tool(R.drawable.ic_wrench, title, color = if (host.maintenance) colors.warn else colors.secondary) {
                if (host.maintenance) {
                    model.run(session, title, Action.SetMaintenance(host.name, false))
                } else {
                    isAsking = true
                }
            }
        }
    }
    if (isAsking) {
        Question(title, stringResource(R.string.start), { isAsking = false }, isDangerous = true, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.SetMaintenance(host.name, true))
                isAsking = false
            }
        }) { Text(stringResource(R.string.maintenance_note, host.name)) }
    }
}

@Composable
private fun BackupsCard(model: AppModel, session: Session) = Card {
    Trouble(session.repositories.problem)
    val repositories = session.repositories.value ?: return@Card
    if (repositories.isEmpty()) {
        Muted(stringResource(R.string.repositories_empty))
        return@Card
    }
    var chosen by rememberSaveable { mutableStateOf<String?>(null) }
    val repository = repositories.find { it.name == chosen } ?: repositories.first()
    var sets by remember(repository.name) { mutableStateOf<List<BackupSet>?>(null) }
    var problem by remember(repository.name) { mutableStateOf<String?>(null) }
    // Again after every snapshot.
    LaunchedEffect(repository.name, session.repositories.value) {
        session.ask({
            sets = session.cluster.backups(repository.name)
            problem = null
        }) { problem = it }
    }
    if (repositories.size > 1) {
        Pills(repositories.map { it.name to it.name }, repository.name, Modifier.padding(bottom = 6.dp)) { chosen = it }
    }
    if (repository.available == false) Trouble("${repository.name}: ${stringResource(R.string.repository_missing)}")
    Trouble(problem)
    if (sets?.isEmpty() == true) Muted(stringResource(R.string.backups_empty))
    sets.orEmpty().forEach { set ->
        val latest = set.points.lastOrNull() ?: return@forEach
        Row(Modifier.padding(top = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Text("${set.vmid} ${set.name}", Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
            Muted(stringResource(R.string.repository_stored, formatBytes(set.storedBytes.toLong())))
        }
        PointEntry(model, session, set, latest)
    }
    val recoveries = session.recoveries.value.orEmpty()
    if (recoveries.isNotEmpty()) {
        Text(stringResource(R.string.recoveries), Modifier.padding(top = 10.dp), style = MaterialTheme.typography.titleSmall)
        recoveries.forEach { recovery ->
            Entry("${recovery.vmid} ${recovery.name}", detail = recovery.error ?: "${recovery.purpose}, ${recovery.repository}")
        }
    }
}

@Composable
private fun RescueCard(model: AppModel, session: Session) = Card {
    var isAsking by rememberSaveable { mutableStateOf(false) }
    CardTitle(stringResource(R.string.rescue), R.drawable.ic_life_buoy)
    Muted(stringResource(R.string.rescue_note), Modifier.padding(bottom = 10.dp))
    val stopped = session.workloads.value.orEmpty().filter { it.isVm && it.status == Status.STOPPED && !it.isTemplate }
    if (stopped.isEmpty()) {
        Muted(stringResource(R.string.rescue_nothing))
    } else {
        Secondary(stringResource(R.string.rescue), icon = R.drawable.ic_play) { isAsking = true }
    }
    if (isAsking) RescueQuestion(model, session, stopped) { isAsking = false }
}
