package com.whiterve.android.ui

import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.res.stringResource
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.SnapshotItem
import com.whiterve.android.bridge.SnapshotPhase
import com.whiterve.android.bridge.SnapshotQuality
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkloadDetails
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.ui.theme.WhiteR

@Composable
fun SnapshotsCard(model: AppModel, session: Session, workload: WorkloadItem, details: WorkloadDetails?) {
    var isAsking by rememberSaveable { mutableStateOf(false) }
    Card(
        title = stringResource(R.string.snapshots),
        right = {
            if (session.canOperate && !workload.isTemplate) {
                Secondary(stringResource(R.string.snapshot), icon = R.drawable.ic_camera) { isAsking = true }
            }
        },
    ) {
        details?.restoring?.let { Trouble(stringResource(R.string.snapshot_restoring, it)) }
        val snapshots = details?.snapshots.orEmpty()
        if (snapshots.isEmpty()) Muted(stringResource(if (details == null) R.string.loading else R.string.snapshots_empty))
        snapshots.forEachIndexed { index, snapshot ->
            if (index > 0) Line()
            SnapshotEntry(model, session, workload, snapshot)
        }
    }
    if (isAsking) SnapshotQuestion(model, session, workload) { isAsking = false }
}

@Composable
private fun SnapshotEntry(model: AppModel, session: Session, workload: WorkloadItem, snapshot: SnapshotItem) {
    var isRestoring by rememberSaveable(snapshot.name) { mutableStateOf(false) }
    var isDeleting by rememberSaveable(snapshot.name) { mutableStateOf(false) }
    var isCloning by rememberSaveable(snapshot.name) { mutableStateOf(false) }
    val confirm = rememberConfirmation()
    val isReady = snapshot.phase == SnapshotPhase.READY
    val quality = when {
        !isReady -> R.string.snapshot_incomplete
        snapshot.quality == SnapshotQuality.STOPPED -> R.string.snapshot_stopped
        snapshot.quality == SnapshotQuality.FILE_SYSTEMS -> R.string.snapshot_files
        else -> R.string.snapshot_power_loss
    }
    val facts = listOf(formatTime(snapshot.createdUtc), snapshot.createdBy, stringResource(quality))
    val about = listOf(snapshot.description, facts.joinToString(" \u00B7 ")).filter { it.isNotBlank() }
    Entry(snapshot.name, detail = about.joinToString("\n")) {
        if (session.canOperate) {
            val use = listOf(
                Choice(stringResource(R.string.snapshot_restore), R.drawable.ic_rotate_ccw) { isRestoring = true },
                Choice(stringResource(R.string.snapshot_clone), R.drawable.ic_copy) { isCloning = true },
            )
            val delete = Choice(stringResource(R.string.delete), R.drawable.ic_trash_2, isDangerous = true) { isDeleting = true }
            More("${stringResource(R.string.more)}: ${snapshot.name}", listOf(use.takeIf { isReady }.orEmpty(), listOf(delete)))
        }
    }
    if (isCloning) CloneQuestion(model, session, workload, snapshot.name) { isCloning = false }
    if (isRestoring) {
        val title = stringResource(R.string.job_restore_snapshot, workload.name, snapshot.name)
        val isStopped = workload.status == Status.STOPPED
        Question(
            title,
            stringResource(R.string.snapshot_restore),
            { isRestoring = false },
            isDangerous = true,
            canConfirm = isStopped,
            onConfirm = {
                confirm(title) {
                    model.run(session, title, Action.RestoreSnapshot(workload.vmid, snapshot.name))
                    isRestoring = false
                }
            },
        ) {
            Text(stringResource(R.string.snapshot_restore_note))
            if (!isStopped) Trouble(stringResource(R.string.snapshot_restore_stopped))
        }
    }
    if (isDeleting) {
        val title = stringResource(R.string.job_delete_snapshot, workload.name, snapshot.name)
        Question(title, stringResource(R.string.delete), { isDeleting = false }, isDangerous = true, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.DeleteSnapshot(workload.vmid, snapshot.name))
                isDeleting = false
            }
        }) { Text(stringResource(R.string.snapshot_delete_note)) }
    }
}

@Composable
fun SnapshotQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
    var name by rememberSaveable { mutableStateOf("") }
    var description by rememberSaveable { mutableStateOf("") }
    val isNamed = isSnapshotName(name.trim())
    val title = stringResource(R.string.job_snapshot, workload.name)
    Question(title, stringResource(R.string.snapshot), onClose, canConfirm = isNamed, onConfirm = {
        model.run(session, title, Action.Snapshot(workload.vmid, name.trim().ifEmpty { null }, description.trim()))
        onClose()
    }) {
        Muted(stringResource(R.string.snapshot_note))
        val hint = stringResource(R.string.snapshot_name_hint)
        Field(stringResource(R.string.name), name, hint = hint, problem = hint.takeIf { !isNamed }) { name = it }
        Field(stringResource(R.string.description), description, isLast = true) { description = it }
    }
}

/** Names become part of the names of volumes. Without one, it is the current time. */
fun isSnapshotName(name: String) = name.isEmpty() ||
    name.length <= 32 && name.all { it in 'a'..'z' || it in '0'..'9' || it == '-' } && name.first() != '-' && name.last() != '-'
