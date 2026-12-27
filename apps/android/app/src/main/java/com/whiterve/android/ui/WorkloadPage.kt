package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.HorizontalDivider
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
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkloadDetails
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.Crimson
import com.whiterve.android.ui.theme.WhiteR

@Composable
fun PageBar(title: String, onBack: () -> Unit) = Column {
    Row(
        Modifier.fillMaxWidth().padding(end = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Tool(R.drawable.ic_chevron_left, stringResource(R.string.back), onClick = onBack)
        Text(title, style = MaterialTheme.typography.titleLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
    HorizontalDivider(color = WhiteR.colors.border)
}

/** What someone wants to do with a workload, and has to say more about. */
private enum class Asked { SNAPSHOT, BACKUP, REBOOT, RESCUE, DELETE, DESKTOP, UPDATE }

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
    var asked by rememberSaveable { mutableStateOf<Asked?>(null) }

    Column {
        PageBar(workload.label) { model.page = null }
        LazyColumn(contentPadding = PaddingValues(14.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            if (session.canOperate && !workload.isTemplate) item(key = "actions") { Actions(model, session, workload) { asked = it } }
            item(key = "facts") { Facts(workload, details, problem) }
            val services = details?.services.orEmpty()
            if (services.isNotEmpty()) {
                item(key = "services") { Heading(stringResource(R.string.detail_services), R.drawable.ic_box) }
                item(key = "service-list") {
                    Card {
                        services.forEach { service ->
                            val isUp = service.state == "running"
                            Entry(service.name, detail = service.image, left = { Dot(if (isUp) WhiteR.colors.ok else WhiteR.colors.muted) }) {
                                if (isUp && session.canOperate) {
                                    Tool(R.drawable.ic_terminal, "${stringResource(R.string.console_shell)} ${service.name}") {
                                        model.openShell(session, workload, service.name)
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if (!workload.isTemplate) {
                item(key = "past") { Heading(stringResource(R.string.past), R.drawable.ic_activity) }
                item(key = "past-card") {
                    PastCard(session, PastMetric.entries - PastMetric.POWER, vmid.toInt()) { session.cluster.workloadPast(vmid, it) }
                }
            }
            item(key = "snapshots") { Heading(stringResource(R.string.snapshots), R.drawable.ic_history) }
            item(key = "snapshot-list") { SnapshotsCard(model, session, workload, details) }
            item(key = "points") { Heading(stringResource(R.string.detail_points), R.drawable.ic_archive_restore) }
            item(key = "point-list") {
                val backups = details?.backups.orEmpty()
                Card {
                    if (details != null && backups.all { it.points.isEmpty() }) Muted(stringResource(R.string.detail_points_empty))
                    backups.forEach { set ->
                        set.points.reversed().take(10).forEach { PointEntry(model, session, set, it) }
                    }
                }
            }
            item(key = "audit") { Heading(stringResource(R.string.detail_audit), R.drawable.ic_list_checks) }
            item(key = "audit-list") {
                val audit = details?.audit.orEmpty()
                Card {
                    if (details != null && audit.isEmpty()) Muted(stringResource(R.string.detail_audit_empty))
                    audit.take(20).forEach { entry ->
                        val who = if (entry.viaMcp) "${entry.actor} (MCP)" else entry.actor
                        Column(Modifier.padding(vertical = 5.dp)) {
                            Number("${entry.action}  ${entry.outcome}", size = 12)
                            Muted("$who, ${formatTime(entry.timeUtc)}")
                        }
                    }
                }
            }
        }
    }
    asked?.let { Ask(model, session, workload, it) { asked = null } }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Actions(model: AppModel, session: Session, workload: WorkloadItem, onAsk: (Asked) -> Unit) = FlowRow(
    horizontalArrangement = Arrangement.spacedBy(8.dp),
) {
    val confirm = rememberConfirmation()
    val isolate = stringResource(R.string.job_isolate, workload.name)
    val release = stringResource(R.string.job_release, workload.name)
    if (workload.isRunning) {
        if (workload.isVm) {
            Primary(stringResource(R.string.console_screen), icon = R.drawable.ic_monitor) { model.openScreen(session, workload) }
            Secondary(stringResource(R.string.console_serial), icon = R.drawable.ic_terminal) { model.openShell(session, workload) }
            Secondary(stringResource(R.string.remote_desktop), icon = R.drawable.ic_mouse_pointer_2) { onAsk(Asked.DESKTOP) }
        } else if (workload.kind == Kind.CONTAINER) {
            Primary(stringResource(R.string.console_shell), icon = R.drawable.ic_terminal) { model.openShell(session, workload) }
        }
    }
    Power(model, session, workload)
    if (workload.isRunning) {
        Secondary(stringResource(R.string.reboot), icon = R.drawable.ic_rotate_ccw) { onAsk(Asked.REBOOT) }
    }
    Secondary(stringResource(R.string.snapshot), icon = R.drawable.ic_history) { onAsk(Asked.SNAPSHOT) }
    Secondary(stringResource(R.string.back_up), icon = R.drawable.ic_archive_restore) { onAsk(Asked.BACKUP) }
    if (workload.kind == Kind.STACK && workload.isRunning) {
        Secondary(stringResource(R.string.apps_update), icon = R.drawable.ic_refresh_cw) { onAsk(Asked.UPDATE) }
    }
    if (workload.isVm && workload.status == Status.STOPPED) {
        Secondary(stringResource(R.string.rescue), icon = R.drawable.ic_life_buoy) { onAsk(Asked.RESCUE) }
    }
    if (workload.status == Status.ISOLATED) {
        Secondary(stringResource(R.string.release), icon = R.drawable.ic_shield_check) {
            confirm(release) { model.run(session, release, Action.Release(workload.vmid)) }
        }
    } else if (workload.isRunning) {
        Secondary(stringResource(R.string.isolate), icon = R.drawable.ic_shield_alert, color = Crimson) {
            confirm(isolate) { model.run(session, isolate, Action.Isolate(workload.vmid)) }
        }
    }
    if (workload.status == Status.STOPPED) {
        Secondary(stringResource(R.string.delete), icon = R.drawable.ic_trash_2, color = WhiteR.colors.err) { onAsk(Asked.DELETE) }
    }
}

@Composable
private fun Facts(workload: WorkloadItem, details: WorkloadDetails?, problem: String?) = Card {
    Row(Modifier.padding(bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(stringResource(R.string.detail_about), Modifier.weight(1f), style = MaterialTheme.typography.titleSmall)
        Badge(name(workload.status), color(workload.status, WhiteR.colors))
    }
    Fact(stringResource(R.string.project), workload.project)
    Fact(stringResource(R.string.host), workload.host)
    Fact(stringResource(R.string.processors), workload.vcpus.toString())
    Fact(stringResource(R.string.memory), formatBytes(workload.memory.toLong()))
    val addresses = (listOfNotNull(workload.address) + details?.addresses.orEmpty()).distinct()
    addresses.forEach { Fact(stringResource(R.string.address), it) }
    workload.tailnetName?.let { Fact(stringResource(R.string.name_in_tailnet), it) }
    val yes = stringResource(R.string.yes)
    if (workload.hasVtpm) Fact(stringResource(R.string.vtpm), yes)
    if (details?.autostart == true) Fact(stringResource(R.string.autostart), yes)
    if (details?.highAvailability == true) Fact(stringResource(R.string.high_availability), yes)
    if (details == null && problem == null) Muted(stringResource(R.string.loading))
    Trouble(problem)
}

@Composable
fun PointEntry(model: AppModel, session: Session, set: BackupSet, point: RestorePoint) {
    var isRestoring by rememberSaveable { mutableStateOf(false) }
    val test = stringResource(R.string.job_test, set.name)
    val until = point.protectedUntilUtc?.let { stringResource(R.string.protected_until, formatTime(it)) }
    Entry(
        formatTime(point.takenUtc),
        detail = listOfNotNull(set.repository, formatBytes(point.diskBytes.toLong()), until).joinToString(", "),
    ) {
        if (session.canOperate) {
            Tool(R.drawable.ic_shield_check, stringResource(R.string.backup_test)) {
                val action = Action.TestBackup(set.repository, set.workloadId, point.id)
                model.run(session, test, action, setOf(Topic.RECOVERIES))
            }
            Tool(R.drawable.ic_archive_restore, stringResource(R.string.restore)) { isRestoring = true }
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
private fun Ask(model: AppModel, session: Session, workload: WorkloadItem, asked: Asked, onClose: () -> Unit) {
    val confirm = rememberConfirmation()
    when (asked) {
        Asked.SNAPSHOT -> SnapshotQuestion(model, session, workload, onClose)
        Asked.BACKUP -> BackupQuestion(model, session, workload, onClose)
        Asked.RESCUE -> RescueQuestion(model, session, listOf(workload), onClose)
        Asked.DESKTOP -> DesktopQuestion(model, session, workload, onClose)
        Asked.UPDATE -> UpdateQuestion(model, session, workload, onClose)
        Asked.REBOOT -> {
            val title = stringResource(R.string.job_reboot, workload.name)
            Question(title, stringResource(R.string.reboot), onClose, onConfirm = {
                confirm(title) {
                    model.run(session, title, Action.Restart(workload.vmid))
                    onClose()
                }
            }) { Muted(stringResource(R.string.stop_graceful)) }
        }
        Asked.DELETE -> {
            val title = stringResource(R.string.job_delete, workload.name)
            Question(title, stringResource(R.string.delete), onClose, isDangerous = true, onConfirm = {
                confirm(title) {
                    model.run(session, title, Action.Delete(workload.vmid))
                    onClose()
                }
            }) { Text(stringResource(R.string.delete_note, workload.label)) }
        }
    }
}

@Composable
private fun BackupQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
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
