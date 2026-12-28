package com.whiterve.android.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.DiskItem
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic

private const val GIB = 1024uL * 1024uL * 1024uL

/** Makes another workload, from how this one is now or from how it was in a snapshot. */
@Composable
fun CloneQuestion(model: AppModel, session: Session, workload: WorkloadItem, snapshot: String?, onClose: () -> Unit) {
    LaunchedEffect(session) { session.refresh(setOf(Topic.INSTALLED)) }
    val isApp = session.installed.value.orEmpty().any { it.vmid == workload.vmid }
    val used = session.workloads.value.orEmpty().map { it.vmid }
    var name by rememberSaveable { mutableStateOf("${workload.name}-${if (workload.isTemplate) "01" else "copy"}") }
    var number by rememberSaveable { mutableStateOf(freeNumber(used).toString()) }
    var project by rememberSaveable { mutableStateOf(workload.project) }
    var isLinked by rememberSaveable { mutableStateOf(true) }
    var compose by rememberSaveable { mutableStateOf(workload.compose.orEmpty()) }
    var starts by rememberSaveable { mutableStateOf(workload.isTemplate) }
    val vmid = number.toUIntOrNull()?.takeIf { it !in used }
    // Two stacks cannot answer at the same ports. Applications get other ones by themselves.
    val hasCompose = workload.compose != null && !isApp
    val isComplete = vmid != null && isHostName(name) && (!hasCompose || compose.isNotBlank())
    val title = stringResource(R.string.job_clone, workload.name)
    Question(title, stringResource(R.string.clone), onClose, canConfirm = isComplete, onConfirm = {
        if (vmid != null) {
            val action = Action.Clone(
                vmid = workload.vmid,
                snapshot = snapshot,
                newVmid = vmid,
                name = name,
                project = project,
                linked = isLinked.takeIf { workload.isTemplate },
                compose = compose.takeIf { hasCompose },
                start = starts,
            )
            model.run(session, title, action, Topic.OVERVIEW + Topic.INSTALLED)
            onClose()
        }
    }) {
        when {
            snapshot != null -> Muted(stringResource(R.string.clone_snapshot, snapshot))
            hasCompose -> Muted(stringResource(R.string.clone_stack))
            isApp -> Muted(stringResource(R.string.clone_app))
        }
        Field(stringResource(R.string.name), name) { name = it.trim() }
        Field(
            stringResource(R.string.number),
            number,
            problem = stringResource(R.string.field_number).takeIf { vmid == null },
            keyboard = KeyboardType.Number,
        ) { number = it }
        Chooser(stringResource(R.string.project), session.projects.map { it to it }, project) { project = it }
        if (workload.isTemplate) {
            Label(stringResource(R.string.clone_way))
            Segments(
                listOf(true to stringResource(R.string.clone_linked), false to stringResource(R.string.clone_full)),
                isLinked,
            ) { isLinked = it }
            Muted(stringResource(R.string.clone_hint))
        }
        if (hasCompose) Field("Compose", compose, lines = 6) { compose = it }
        Toggle(stringResource(R.string.start_afterwards), starts) { starts = it }
    }
}

/** The new size, `null` unless it is larger. */
fun largerSize(text: String, current: ULong): UInt? = text.trim().toUIntOrNull()?.takeIf { it.toULong() * GIB > current }

@Composable
fun GrowQuestion(model: AppModel, session: Session, workload: WorkloadItem, disk: DiskItem, onClose: () -> Unit) {
    val current = (disk.size / GIB).toInt()
    var text by rememberSaveable { mutableStateOf((current + 10).toString()) }
    val size = largerSize(text, disk.size)
    val title = stringResource(R.string.job_grow, workload.name)
    Question(title, stringResource(R.string.grow), onClose, canConfirm = size != null, onConfirm = {
        if (size != null) {
            model.run(session, title, Action.GrowDisk(workload.vmid, disk.id, size))
            onClose()
        }
    }) {
        Muted(stringResource(if (workload.isVm) R.string.grow_note_vm else R.string.grow_note))
        Field(
            stringResource(R.string.grow_size),
            text,
            problem = stringResource(R.string.grow_larger, current).takeIf { size == null },
            keyboard = KeyboardType.Number,
            isLast = true,
        ) { text = it }
    }
}
