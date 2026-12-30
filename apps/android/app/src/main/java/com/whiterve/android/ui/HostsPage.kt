package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.Host
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR
import kotlinx.coroutines.launch

@Composable
fun HostsPage(model: AppModel, session: Session, onBack: () -> Unit) = Refreshed(
    session,
    if (session.isAdmin) Topic.HOSTS + Topic.HOST else Topic.HOSTS,
) {
    val hosts = session.hosts
    item(key = "head") { SubpageHead(stringResource(R.string.hosts), stringResource(R.string.kpi_of_hosts, hosts.count { it.online }, hosts.size), onBack) }
    item(key = "problem") { Trouble(session.state.problem) }
    items(hosts.size, key = { "host ${hosts[it].name}" }) { HostCard(model, session, hosts[it]) }
    item(key = "energy") { EnergyCard(session) }
    if (hosts.size > 1) item(key = "choice") { HostChoice(session) }
    if (session.isAdmin) {
        item(key = "checkup") { CheckupCard(session) }
        item(key = "version") { VersionCard(model, session) }
        item(key = "battery") { BatteryCard(model, session) }
    }
    item(key = "disks") { DisksCard(session) }
    if (session.isAdmin) item(key = "pool disks") { PoolDisksCard(model, session) }
}

@Composable
private fun HostCard(model: AppModel, session: Session, host: Host) = Card {
    var isAsking by rememberSaveable(host.name) { mutableStateOf(false) }
    val confirm = rememberConfirmation()
    val locale = LocalConfiguration.current.locales[0]
    val title = stringResource(R.string.job_maintenance, host.name)
    val (text, color) = condition(host)
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Row(Modifier.weight(1f), Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
            Text(host.name, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Condition(text, color)
        }
        if (session.isAdmin && host.online) {
            val begin = stringResource(if (host.maintenance) R.string.maintenance_end else R.string.maintenance_begin)
            val choice = Choice(begin, R.drawable.ic_wrench) {
                if (host.maintenance) model.run(session, title, Action.SetMaintenance(host.name, false)) else isAsking = true
            }
            More("${stringResource(R.string.more)}: ${host.name}", listOf(listOf(choice)), Modifier.slim())
        }
    }
    if (host.online) {
        Column(Modifier.padding(top = 14.dp, bottom = 6.dp), Arrangement.spacedBy(14.dp)) {
            Measure(stringResource(R.string.kpi_cpu), formatPercent(host.cpuPct), host.cpuPct / 100)
            val memory = "${formatBytes(host.memoryUsed.toLong())} / ${formatBytes(host.memoryTotal.toLong())}"
            Measure(stringResource(R.string.memory), memory, host.memoryShare)
        }
        Fact(stringResource(R.string.disk_health), formatPercent(host.healthPct.toFloat()))
        host.watts?.let { Fact(stringResource(R.string.energy_now), "%.0f W".format(locale, it)) }
    }
    if (isAsking) {
        Question(title, stringResource(R.string.maintenance_begin), { isAsking = false }, isDangerous = true, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.SetMaintenance(host.name, true))
                isAsking = false
            }
        }) { Text(stringResource(R.string.maintenance_note, host.name), style = MaterialTheme.typography.bodyMedium) }
    }
}

@Composable
private fun EnergyCard(session: Session) = Card(title = stringResource(R.string.energy)) {
    Trouble(session.energy.problem)
    val energy = session.energy.value ?: return@Card
    val locale = LocalConfiguration.current.locales[0]
    Fact(stringResource(R.string.energy_now), energy.watts?.let { "%.0f W".format(locale, it) } ?: stringResource(R.string.energy_unknown))
    Fact(stringResource(R.string.energy_month), "%.1f kWh".format(locale, energy.kwh))
    energy.cost?.let { Fact(stringResource(R.string.energy_cost), "%.2f %s".format(locale, it, energy.currency.orEmpty())) }
}

/** What is below it is different on every host. */
@Composable
private fun HostChoice(session: Session) {
    val scope = rememberCoroutineScope()
    val names = session.hosts.filter { it.online }.map { it.name }
    // The one that is connected says its name together with its disks.
    val chosen = session.host ?: session.health.value?.host
    Segments(names.map { it to it }, chosen) { scope.launch { session.lookAt(it) } }
}

@Composable
private fun DisksCard(session: Session) {
    val health = session.health.value
    val name = stringResource(R.string.disks)
    Card(title = health?.let { "$name, ${it.host}" } ?: name) {
        Trouble(session.health.problem)
        if (health?.disks?.isEmpty() == true) Muted(stringResource(R.string.disks_empty))
        health?.disks.orEmpty().forEachIndexed { index, disk ->
            if (index > 0) Line()
            val left = disk.remainingPct?.let { stringResource(R.string.disk_remaining, it.toInt()) }
            val warmth = disk.temperatureC?.let { "$it \u00B0C" }
            Entry(
                disk.device,
                detail = "${disk.model}\n${listOfNotNull(formatBytes(disk.capacity.toLong()), left, warmth).joinToString()}",
            ) {
                val text = if (disk.isFailing) R.string.disk_failing else R.string.disk_healthy
                Condition(stringResource(text), if (disk.isFailing) WhiteR.colors.err else WhiteR.colors.ok)
            }
        }
    }
}
