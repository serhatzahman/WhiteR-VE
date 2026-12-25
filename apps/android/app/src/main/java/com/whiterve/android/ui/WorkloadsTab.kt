package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.Page
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.Kind
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

private enum class Filter { ALL, VM, CT }

@Composable
fun WorkloadsTab(model: AppModel, session: Session) {
    var filter by rememberSaveable { mutableStateOf(Filter.ALL) }
    var search by rememberSaveable { mutableStateOf("") }
    val all = session.workloads.value.orEmpty()
    val shown = all.filter { workload ->
        val isKind = when (filter) {
            Filter.ALL -> true
            Filter.VM -> workload.kind == Kind.VM
            Filter.CT -> workload.kind != Kind.VM
        }
        isKind && search.trim().let { it in workload.label || workload.project.contains(it, ignoreCase = true) || workload.name.contains(it, ignoreCase = true) }
    }
    Refreshed(session, setOf(Topic.WORKLOADS)) {
        item(key = "filter") {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Pills(
                    listOf(
                        Filter.ALL to "${stringResource(R.string.filter_all)} ${all.size}",
                        Filter.VM to "${stringResource(R.string.filter_vm)} ${all.count { it.isVm }}",
                        Filter.CT to "${stringResource(R.string.filter_ct)} ${all.count { !it.isVm }}",
                    ),
                    filter,
                ) { filter = it }
                if (all.size > 6) Field(stringResource(R.string.search), search, isLast = true) { search = it }
                Trouble(session.workloads.problem)
            }
        }
        if (shown.isEmpty() && session.workloads.value != null) {
            item(key = "empty") {
                Muted(stringResource(if (all.isEmpty()) R.string.workloads_empty else R.string.nothing_found), Modifier.padding(8.dp))
            }
        }
        items(shown.size, key = { shown[it].id }) { WorkloadCard(model, session, shown[it]) }
    }
}

@Composable
private fun WorkloadCard(model: AppModel, session: Session, workload: WorkloadItem) = Card(
    onClick = { model.page = Page.Workload(workload.vmid) },
) {
    val colors = WhiteR.colors
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Picture(workload.icon, Modifier.size(20.dp), colors.secondary)
        Column(Modifier.weight(1f)) {
            Row(horizontalArrangement = Arrangement.spacedBy(7.dp), verticalAlignment = Alignment.CenterVertically) {
                Number(workload.vmid.toString(), color = colors.muted, size = 12)
                Text(workload.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
            Muted(listOfNotNull(workload.project, workload.host, workload.address).joinToString("  "), lines = 1)
        }
        if (workload.isTemplate) {
            Badge(stringResource(R.string.template), colors.muted)
        } else {
            Badge(name(workload.status), color(workload.status, colors))
        }
    }
    val usage = session.usage[workload.vmid]
    if (usage != null && workload.isRunning) {
        Row(Modifier.padding(top = 12.dp), horizontalArrangement = Arrangement.spacedBy(16.dp)) {
            // The server counts in percent of one processor, and the emulation of devices on top.
            val cpu = (usage.cpuPct / 100 / workload.vcpus.toInt().coerceAtLeast(1)).coerceAtMost(1f)
            Load(stringResource(R.string.kpi_cpu), cpu, formatPercent(cpu * 100), Modifier.weight(1f))
            val memory = usage.memory.toFloat() / workload.memory.toLong().coerceAtLeast(1)
            Load(stringResource(R.string.kpi_memory), memory, formatBytes(usage.memory.toLong()), Modifier.weight(1f))
        }
    }
    if (session.canOperate && !workload.isTemplate) {
        Row(Modifier.fillMaxWidth().padding(top = 10.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Power(model, session, workload, Modifier.weight(1f))
            if (workload.isRunning && workload.kind != Kind.STACK) {
                val icon = if (workload.isVm) R.drawable.ic_monitor else R.drawable.ic_terminal
                val text = if (workload.isVm) R.string.console_screen else R.string.console_shell
                Secondary(stringResource(text), Modifier.weight(1f), icon) { model.openBest(session, workload) }
            } else {
                Box(Modifier.weight(1f))
            }
        }
    }
}

@Composable
private fun Load(name: String, share: Float, value: String, modifier: Modifier) = Column(modifier, Arrangement.spacedBy(5.dp)) {
    Row {
        Muted(name, Modifier.weight(1f))
        Number(value, color = WhiteR.colors.secondary, size = 11)
    }
    Meter(share)
}

/** Starts it, or asks how it should stop. */
@Composable
fun Power(model: AppModel, session: Session, workload: WorkloadItem, modifier: Modifier = Modifier) {
    var isAsking by rememberSaveable { mutableStateOf(false) }
    val startTitle = stringResource(R.string.job_start, workload.name)
    if (workload.status == Status.STOPPED || workload.status == Status.ERROR) {
        Secondary(stringResource(R.string.start), modifier, R.drawable.ic_play) {
            model.run(session, startTitle, Action.Start(workload.vmid))
        }
    } else {
        Secondary(stringResource(R.string.stop), modifier, R.drawable.ic_power, enabled = workload.isRunning) { isAsking = true }
    }
    if (isAsking) StopQuestion(model, session, workload) { isAsking = false }
}

@Composable
private fun StopQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
    var isForced by rememberSaveable { mutableStateOf(false) }
    val title = stringResource(R.string.job_stop, workload.name)
    val confirm = rememberConfirmation()
    Question(title, stringResource(R.string.stop), onClose, isDangerous = true, onConfirm = {
        confirm(title) {
            model.run(session, title, Action.Stop(workload.vmid, isForced))
            onClose()
        }
    }) {
        Pills(
            listOf(false to stringResource(R.string.stop_graceful), true to stringResource(R.string.stop_force)),
            isForced,
        ) { isForced = it }
        Muted(stringResource(R.string.stop_hint))
    }
}
