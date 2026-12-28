package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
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
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.Progress
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.BackupSet
import com.whiterve.android.bridge.FileKind
import com.whiterve.android.bridge.Kind
import com.whiterve.android.bridge.RestorePoint
import com.whiterve.android.bridge.SourceFile
import com.whiterve.android.bridge.StackService
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkloadDetails
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

@Composable
fun PageBar(title: String, onBack: () -> Unit, right: @Composable RowScope.() -> Unit = {}) = Column {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = 4.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Tool(R.drawable.ic_chevron_left, stringResource(R.string.back), onClick = onBack)
        Text(
            title,
            Modifier.weight(1f).padding(horizontal = 4.dp).semantics { heading() },
            style = MaterialTheme.typography.titleLarge,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        right()
    }
    Line()
}

private enum class Part(val label: Int) {
    SUMMARY(R.string.tab_summary),
    SNAPSHOTS(R.string.snapshots),
    BACKUPS(R.string.backups),
    AUDIT(R.string.detail_audit),
}

@Composable
fun WorkloadPage(model: AppModel, session: Session, vmid: UInt) {
    val workload = session.workload(vmid)
    if (workload == null) {
        // Someone has deleted it.
        LaunchedEffect(session.workloads.value) { if (session.workloads.value != null) model.page = null }
        return
    }
    var details by remember(vmid) { mutableStateOf<WorkloadDetails?>(null) }
    var problem by remember(vmid) { mutableStateOf<String?>(null) }
    LaunchedEffect(vmid, workload.status, model.jobs.count { it.progress is Progress.Done }) {
        session.ask({
            details = session.cluster.details(vmid)
            problem = null
        }) { problem = it }
    }
    var part by rememberSaveable { mutableStateOf(Part.SUMMARY) }
    Column(horizontalAlignment = Alignment.CenterHorizontally) {
        PageBar(workload.name, { model.page = null }) { WorkloadMenu(model, session, workload, isShort = true) }
        LazyColumn(
            Modifier.fillMaxHeight().widthIn(max = 720.dp),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item(key = "head") { Head(model, session, workload) }
            item(key = "parts") { Tabs(Part.entries.map { it to stringResource(it.label) }, part) { part = it } }
            if (problem != null) item(key = "problem") { Trouble(problem) }
            when (part) {
                Part.SUMMARY -> summary(model, session, workload, details)
                Part.SNAPSHOTS -> item(key = "snapshots") { SnapshotsCard(model, session, workload, details) }
                Part.BACKUPS -> item(key = "backups") { WorkloadBackupsCard(model, session, workload, details) }
                Part.AUDIT -> item(key = "audit") { AuditCard(details) }
            }
        }
    }
}

/** How it is, and the few things that are done most often. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Head(model: AppModel, session: Session, workload: WorkloadItem) = Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
    val colors = WhiteR.colors
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (workload.isTemplate) {
            Condition(stringResource(R.string.template), colors.muted)
        } else {
            Condition(name(workload.status), color(workload.status, colors))
        }
        Muted(workload.about)
    }
    if (!session.canOperate || workload.isTemplate) return@Column
    var asked by rememberSaveable { mutableStateOf<Asked?>(null) }
    val start = stringResource(R.string.job_start, workload.name)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
        if (workload.canStart) {
            Primary(stringResource(R.string.start), icon = R.drawable.ic_play) { model.run(session, start, Action.Start(workload.vmid)) }
        }
        if (workload.isRunning) {
            if (workload.isVm) {
                Primary(stringResource(R.string.console_screen), icon = R.drawable.ic_monitor) { model.openScreen(session, workload) }
            } else if (workload.kind == Kind.CONTAINER) {
                Primary(stringResource(R.string.console_shell), icon = R.drawable.ic_terminal) { model.openShell(session, workload) }
            }
            Secondary(stringResource(R.string.stop), icon = R.drawable.ic_power) { asked = Asked.STOP }
        }
    }
    asked?.let { Ask(model, session, workload, it) { asked = null } }
}

private fun LazyListScope.summary(model: AppModel, session: Session, workload: WorkloadItem, details: WorkloadDetails?) {
    item(key = "resources") { ResourcesCard(model, session, workload) }
    val services = details?.services.orEmpty()
    if (services.isNotEmpty()) item(key = "services") { ServicesCard(model, session, workload, services) }
    item(key = "labels") { LabelsCard(model, session, workload) }
    if (!workload.isTemplate) {
        item(key = "past") {
            PastCard(session, stringResource(R.string.past), PastMetric.entries - PastMetric.POWER, workload.vmid.toInt()) {
                perProcessor(session.cluster.workloadPast(workload.vmid, it), workload.vcpus.toInt())
            }
        }
    }
    item(key = "network") { NetworkCard(session, workload, details) }
    if (details != null) {
        item(key = "behavior") {
            Card(title = stringResource(R.string.behavior)) {
                fun answer(isTrue: Boolean) = if (isTrue) R.string.yes else R.string.no
                Fact(stringResource(R.string.autostart), stringResource(answer(details.autostart)))
                Fact(stringResource(R.string.high_availability), stringResource(answer(details.highAvailability)))
            }
        }
    }
}

@Composable
private fun ResourcesCard(model: AppModel, session: Session, workload: WorkloadItem) = Card(title = stringResource(R.string.resources)) {
    var growing by rememberSaveable { mutableStateOf<String?>(null) }
    // The file systems of the others belong to the host.
    val mayGrow = session.canOperate && !workload.isTemplate
    val canGrow = mayGrow && (workload.isVm || workload.status == Status.STOPPED)
    val cpu = session.cpuShare(workload)
    val used = session.memoryUsed(workload)
    val total = workload.memory.toLong().coerceAtLeast(1)
    if (cpu != null && used != null) {
        Column(Modifier.padding(bottom = 8.dp), Arrangement.spacedBy(14.dp)) {
            Measure(stringResource(R.string.kpi_cpu), "${formatPercent(cpu * 100)} \u00B7 ${workload.vcpus} vCPU", cpu)
            Measure(stringResource(R.string.memory), "${formatBytes(used)} / ${formatBytes(total)}", used.toFloat() / total)
        }
    } else {
        Fact(stringResource(R.string.processors), workload.vcpus.toString())
        Fact(stringResource(R.string.memory), formatBytes(total))
    }
    workload.disks.forEachIndexed { index, disk ->
        val name = stringResource(R.string.disk) + if (workload.disks.size > 1) " ${index + 1}" else ""
        val about = "${formatBytes(disk.size.toLong())} \u00B7 ${disk.pool}"
        if (canGrow) {
            Entry(name, detail = about) {
                Secondary(stringResource(R.string.grow), icon = R.drawable.ic_hard_drive) { growing = disk.id }
            }
        } else {
            Fact(name, about)
        }
    }
    if (mayGrow && !canGrow) Muted(stringResource(R.string.grow_stopped))
    workload.disks.find { it.id == growing }?.let { GrowQuestion(model, session, workload, it) { growing = null } }
    if (workload.hasVtpm) Fact(stringResource(R.string.vtpm), stringResource(R.string.yes))
}

@Composable
private fun NetworkCard(session: Session, workload: WorkloadItem, details: WorkloadDetails?) = Card(title = stringResource(R.string.network)) {
    val networks = when {
        workload.networks.isNotEmpty() -> workload.networks.joinToString()
        workload.usesHostNetwork -> stringResource(R.string.map_through_host)
        else -> stringResource(R.string.network_none)
    }
    Fact(stringResource(R.string.connection), networks)
    val addresses = (session.addressesOf(workload) + details?.addresses.orEmpty()).distinct()
    if (addresses.isNotEmpty()) Fact(stringResource(R.string.address), addresses.joinToString("\n"))
    workload.tailnetName?.let { Fact(stringResource(R.string.name_in_tailnet), it) }
}

@Composable
private fun ServicesCard(model: AppModel, session: Session, workload: WorkloadItem, services: List<StackService>) =
    Card(title = stringResource(R.string.detail_services)) {
        services.forEachIndexed { index, service ->
            if (index > 0) Line()
            val isUp = service.state == "running"
            Entry(service.name, detail = service.image, left = { Dot(if (isUp) WhiteR.colors.ok else WhiteR.colors.muted) }) {
                if (isUp && session.canOperate) {
                    Tool(R.drawable.ic_terminal, "${stringResource(R.string.console_shell)} ${service.name}") {
                        model.openShell(session, workload, service.name)
                    }
                } else if (!isUp) {
                    Muted(stringResource(R.string.status_stopped))
                }
            }
        }
    }

@Composable
private fun WorkloadBackupsCard(model: AppModel, session: Session, workload: WorkloadItem, details: WorkloadDetails?) {
    var isAsking by rememberSaveable { mutableStateOf(false) }
    val points = details?.backups.orEmpty().flatMap { set -> set.points.map { set to it } }.sortedByDescending { it.second.takenUtc }
    Card(
        title = stringResource(R.string.detail_points),
        right = {
            if (session.canOperate && !workload.isTemplate) {
                Secondary(stringResource(R.string.back_up), icon = R.drawable.ic_archive) { isAsking = true }
            }
        },
    ) {
        if (points.isEmpty()) Muted(stringResource(if (details == null) R.string.loading else R.string.detail_points_empty))
        points.take(30).forEachIndexed { index, (set, point) ->
            if (index > 0) Line()
            PointEntry(model, session, set, point)
        }
    }
    if (isAsking) BackupQuestion(model, session, workload) { isAsking = false }
}

@Composable
private fun AuditCard(details: WorkloadDetails?) = Card(title = stringResource(R.string.detail_audit)) {
    // What was only begun has another entry about how it ended.
    val audit = details?.audit.orEmpty().filter { it.outcome != "intent" }
    if (audit.isEmpty()) Muted(stringResource(if (details == null) R.string.loading else R.string.detail_audit_empty))
    audit.take(50).forEachIndexed { index, entry ->
        if (index > 0) Line()
        val who = if (entry.viaMcp) "${entry.actor} (MCP)" else entry.actor
        val failure = when (entry.outcome) {
            "succeeded" -> null
            "denied", "rejected" -> R.string.outcome_denied
            else -> R.string.outcome_failed
        }
        Entry(entry.action, detail = "$who \u00B7 ${formatTime(entry.timeUtc)}") {
            failure?.let { Condition(stringResource(it), WhiteR.colors.err) }
        }
    }
}

/** A point in time that someone can go back to. Its workload is only named where there are several. */
@Composable
fun PointEntry(model: AppModel, session: Session, set: BackupSet, point: RestorePoint, title: String? = null) {
    var isRestoring by rememberSaveable(point.id) { mutableStateOf(false) }
    val test = stringResource(R.string.job_test, set.name)
    val until = point.protectedUntilUtc?.let { stringResource(R.string.protected_until, formatTime(it)) }
    val time = formatTime(point.takenUtc)
    val facts = if (title == null) {
        listOfNotNull(set.repository, formatBytes(point.diskBytes.toLong()), until).joinToString(" \u00B7 ")
    } else {
        "$time\n${stringResource(R.string.points, set.points.size)} \u00B7 ${formatBytes(set.storedBytes.toLong())}"
    }
    Entry(title ?: time, detail = facts) {
        if (session.canOperate) {
            Tool(R.drawable.ic_shield_check, "${stringResource(R.string.backup_test)}: ${set.name}, $time") {
                val action = Action.TestBackup(set.repository, set.workloadId, point.id)
                model.run(session, test, action, setOf(Topic.RECOVERIES))
            }
            Tool(R.drawable.ic_archive_restore, "${stringResource(R.string.restore)}: ${set.name}, $time") { isRestoring = true }
        }
    }
    if (isRestoring) RestoreQuestion(model, session, set, point) { isRestoring = false }
}

@Composable
private fun RestoreQuestion(model: AppModel, session: Session, set: BackupSet, point: RestorePoint, onClose: () -> Unit) {
    val used = session.workloads.value.orEmpty().map { it.vmid }
    val exists = set.vmid in used
    // The original keeps its number.
    var number by rememberSaveable { mutableStateOf((if (exists) freeNumber(used) else set.vmid).toString()) }
    var name by rememberSaveable { mutableStateOf(if (exists) "${set.name}-copy" else set.name) }
    var isCopy by rememberSaveable { mutableStateOf(exists) }
    var isInstant by rememberSaveable { mutableStateOf(false) }
    var starts by rememberSaveable { mutableStateOf(false) }
    val vmid = number.toUIntOrNull()
    val title = stringResource(R.string.job_restore, set.name)
    Question(title, stringResource(R.string.restore), onClose, canConfirm = vmid != null && name.isNotBlank(), onConfirm = {
        if (vmid != null) {
            val action = Action.Restore(set.repository, set.workloadId, point.id, vmid, name.trim(), isCopy, isInstant, starts)
            model.run(session, title, action, Topic.OVERVIEW + Topic.RECOVERIES)
            onClose()
        }
    }) {
        Muted(stringResource(R.string.restore_note))
        Field(
            stringResource(R.string.number),
            number,
            problem = stringResource(R.string.field_number).takeIf { vmid == null },
            keyboard = KeyboardType.Number,
        ) { number = it }
        Field(stringResource(R.string.name), name, isLast = true) { name = it }
        Toggle(stringResource(R.string.restore_copy), isCopy, hint = stringResource(R.string.restore_copy_hint)) { isCopy = it }
        Toggle(stringResource(R.string.restore_instant), isInstant, hint = stringResource(R.string.restore_instant_hint)) {
            isInstant = it
        }
        if (!isInstant) Toggle(stringResource(R.string.start_afterwards), starts) { starts = it }
    }
}

/** The lowest number from 100 that nothing uses. */
fun freeNumber(used: Collection<UInt>): UInt = generateSequence(100u) { it + 1u }.first { it !in used }

@Composable
fun BackupQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
    LaunchedEffect(session) { session.refresh(setOf(Topic.REPOSITORIES)) }
    val repositories = session.repositories.value.orEmpty().filter { it.available != false }
    var chosen by rememberSaveable { mutableStateOf<String?>(null) }
    val repository = chosen ?: repositories.singleOrNull()?.name
    var isTested by rememberSaveable { mutableStateOf(false) }
    val title = stringResource(R.string.job_back_up, workload.name)
    Question(title, stringResource(R.string.back_up), onClose, canConfirm = repository != null, onConfirm = {
        if (repository != null) {
            model.run(session, title, Action.BackUp(workload.vmid, repository, isTested), setOf(Topic.REPOSITORIES))
            onClose()
        }
    }) {
        Muted(stringResource(R.string.back_up_note))
        if (session.repositories.value?.isEmpty() == true) Trouble(stringResource(R.string.repositories_empty))
        Trouble(session.repositories.problem)
        Chooser(stringResource(R.string.repository), repositories.map { it.name to it.name }, repository) { chosen = it }
        Toggle(stringResource(R.string.backup_test), isTested, hint = stringResource(R.string.backup_test_hint)) { isTested = it }
    }
}

/** What a file is called in lists. */
@Composable
fun describe(file: SourceFile): String {
    val name = listOfNotNull(file.title, file.version).joinToString(" ")
    if (file.catalogId == null) return name
    return "$name (${stringResource(R.string.source_download, formatBytes(file.size.toLong()))})"
}

@Composable
fun RescueQuestion(model: AppModel, session: Session, workloads: List<WorkloadItem>, onClose: () -> Unit) {
    var files by remember { mutableStateOf<List<SourceFile>?>(null) }
    var problem by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(session) { session.ask({ files = session.cluster.files(FileKind.ISO) }) { problem = it } }
    var chosen by rememberSaveable { mutableStateOf<Int?>(null) }
    val workload = workloads.singleOrNull() ?: workloads.find { it.vmid.toInt() == chosen }
    var file by remember { mutableStateOf<SourceFile?>(null) }
    val resources = LocalResources.current
    Question(
        stringResource(R.string.rescue),
        stringResource(R.string.start),
        onClose,
        canConfirm = workload != null && file != null,
        onConfirm = {
            val iso = file
            if (workload != null && iso != null) {
                model.run(session, resources.getString(R.string.job_rescue, workload.name), Action.Rescue(workload.vmid, iso))
                onClose()
            }
        },
    ) {
        Muted(stringResource(R.string.rescue_note))
        if (workloads.isEmpty()) {
            Trouble(stringResource(R.string.rescue_nothing))
        } else if (workloads.size > 1) {
            Chooser(stringResource(R.string.workload), workloads.map { it.vmid.toInt() to it.label }, chosen) { chosen = it }
        } else {
            Text(workloads.first().label, style = MaterialTheme.typography.titleSmall)
        }
        Trouble(problem)
        Chooser(
            stringResource(R.string.iso_file),
            files.orEmpty().map { it to describe(it) },
            file,
            hint = stringResource(R.string.source_hint),
        ) { file = it }
    }
}
