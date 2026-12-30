package com.whiterve.android.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.unit.IntOffset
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
import kotlin.math.roundToInt
import kotlinx.coroutines.launch

/** What someone wants to do with a workload, and has to say more about. */
enum class Asked { STOP, REBOOT, SNAPSHOT, BACKUP, UPDATE, CLONE, RESCUE, DESKTOP, ISOLATE, RELEASE, DELETE }

val WorkloadItem.canStart get() = !isTemplate && (status == Status.STOPPED || status == Status.ERROR)

/** Everything that can be done with a workload. Where there are buttons for the usual things, it `isShort`. */
@Composable
fun WorkloadMenu(model: AppModel, session: Session, workload: WorkloadItem, isShort: Boolean, modifier: Modifier = Modifier) {
    if (!session.canOperate) return
    var asked by rememberSaveable(workload.vmid.toInt()) { mutableStateOf<Asked?>(null) }
    val start = stringResource(R.string.job_start, workload.name)

    @Composable
    fun choice(text: Int, icon: Int, about: Asked, isDangerous: Boolean = false) =
        Choice(stringResource(text), icon, isDangerous) { asked = about }

    val isRunning = workload.isRunning
    val usual = if (isShort) {
        emptyList()
    } else {
        listOfNotNull(
            Choice(stringResource(R.string.detail_about), R.drawable.ic_chevron_right) { model.page = Page.Workload(workload.vmid) },
            Choice(stringResource(R.string.console_screen), R.drawable.ic_monitor) { model.openScreen(session, workload) }
                .takeIf { isRunning && workload.isVm },
            Choice(stringResource(R.string.console_shell), R.drawable.ic_terminal) { model.openShell(session, workload) }
                .takeIf { isRunning && workload.kind == Kind.CONTAINER },
            Choice(stringResource(R.string.start), R.drawable.ic_play) { model.run(session, start, Action.Start(workload.vmid)) }
                .takeIf { workload.canStart },
            choice(R.string.stop, R.drawable.ic_power, Asked.STOP).takeIf { isRunning },
        )
    }
    val power = listOfNotNull(
        choice(R.string.reboot, R.drawable.ic_rotate_ccw, Asked.REBOOT).takeIf { isRunning },
        Choice(stringResource(R.string.console_serial), R.drawable.ic_terminal) { model.openShell(session, workload) }
            .takeIf { isRunning && workload.isVm },
        choice(R.string.remote_desktop, R.drawable.ic_mouse_pointer_2, Asked.DESKTOP).takeIf { isRunning && workload.isVm },
    )
    val clone = choice(R.string.clone, R.drawable.ic_copy, Asked.CLONE)
    val keep = if (workload.isTemplate) {
        listOf(clone)
    } else {
        listOfNotNull(
            clone.takeIf { workload.status == Status.STOPPED },
            choice(R.string.snapshot_take, R.drawable.ic_camera, Asked.SNAPSHOT),
            choice(R.string.back_up, R.drawable.ic_archive, Asked.BACKUP),
            choice(R.string.apps_update, R.drawable.ic_refresh_cw, Asked.UPDATE).takeIf { isRunning && workload.kind == Kind.STACK },
            choice(R.string.rescue, R.drawable.ic_life_buoy, Asked.RESCUE).takeIf { workload.isVm && workload.status == Status.STOPPED },
        )
    }
    val dangerous = listOfNotNull(
        choice(R.string.release, R.drawable.ic_shield_check, Asked.RELEASE).takeIf { workload.status == Status.ISOLATED },
        choice(R.string.isolate, R.drawable.ic_shield_alert, Asked.ISOLATE, true).takeIf { isRunning && workload.status != Status.ISOLATED },
        choice(R.string.delete, R.drawable.ic_trash_2, Asked.DELETE, true).takeIf { workload.status == Status.STOPPED },
    )
    More("${stringResource(R.string.more)}: ${workload.name}", listOf(usual, power, keep, dangerous), modifier)
    asked?.let { Ask(model, session, workload, it) { asked = null } }
}

@Composable
fun Ask(model: AppModel, session: Session, workload: WorkloadItem, asked: Asked, onClose: () -> Unit) {
    val confirm = rememberConfirmation()
    when (asked) {
        Asked.STOP -> StopQuestion(model, session, workload, onClose)
        Asked.SNAPSHOT -> SnapshotQuestion(model, session, workload, onClose)
        Asked.BACKUP -> BackupQuestion(model, session, workload, onClose)
        Asked.RESCUE -> RescueQuestion(model, session, listOf(workload), onClose)
        Asked.DESKTOP -> DesktopQuestion(model, session, workload, onClose)
        Asked.CLONE -> CloneQuestion(model, session, workload, null, onClose)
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
        Asked.ISOLATE -> {
            val title = stringResource(R.string.job_isolate, workload.name)
            Question(title, null, onClose) {
                Text(stringResource(R.string.isolate_about), style = MaterialTheme.typography.bodyMedium)
                Slider(stringResource(R.string.isolate_slide), Modifier.padding(top = 4.dp)) {
                    confirm(title) {
                        model.run(session, title, Action.Isolate(workload.vmid))
                        onClose()
                    }
                }
            }
        }
        Asked.RELEASE -> {
            val title = stringResource(R.string.job_release, workload.name)
            Question(title, stringResource(R.string.release), onClose, onConfirm = {
                confirm(title) {
                    model.run(session, title, Action.Release(workload.vmid))
                    onClose()
                }
            }) { Text(stringResource(R.string.release_note), style = MaterialTheme.typography.bodyMedium) }
        }
        Asked.DELETE -> {
            // A template has no way back, because other machines may share blocks with it.
            var isKept by rememberSaveable { mutableStateOf(!workload.isTemplate) }
            val title = stringResource(R.string.job_delete, workload.name)
            Question(title, stringResource(R.string.delete), onClose, isDangerous = true, onConfirm = {
                confirm(title) {
                    val days = if (isKept) BIN_DAYS.toUByte() else null
                    model.run(session, title, Action.Delete(workload.vmid, days), Topic.OVERVIEW + Topic.DELETED)
                    onClose()
                }
            }) {
                if (!workload.isTemplate) Toggle(stringResource(R.string.bin_keep), isKept) { isKept = it }
                val note = if (isKept) R.string.bin_keep_note else R.string.delete_note
                Text(stringResource(note, workload.label), style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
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
        Segments(
            listOf(false to stringResource(R.string.stop_graceful), true to stringResource(R.string.stop_force)),
            isForced,
        ) { isForced = it }
        Muted(stringResource(R.string.stop_hint))
    }
}

/** Has to be pulled to its end, which does not happen in a pocket. */
@Composable
private fun Slider(text: String, modifier: Modifier = Modifier, onSlid: () -> Unit) {
    val scope = rememberCoroutineScope()
    val position = remember { Animatable(0f) }
    val shape = MaterialTheme.shapes.medium
    val color = WhiteR.colors.err
    BoxWithConstraints(
        modifier
            .fillMaxWidth()
            .height(56.dp)
            .clip(shape)
            .background(color.copy(alpha = 0.1f))
            .border(1.dp, color.copy(alpha = 0.5f), shape)
            // Whoever cannot slide still has to confirm it.
            .clearAndSetSemantics {
                contentDescription = text
                onClick {
                    onSlid()
                    true
                }
            },
    ) {
        val end = with(LocalDensity.current) { (maxWidth - 56.dp).toPx() }
        val share = if (end > 0) position.value / end else 0f
        Box(
            Modifier.fillMaxHeight().width(56.dp + with(LocalDensity.current) { position.value.toDp() })
                .background(color.copy(alpha = 0.22f)),
        )
        Text(
            text,
            Modifier.align(Alignment.Center).padding(start = 48.dp, end = 8.dp).alpha(1 - share.coerceIn(0f, 1f)),
            color = color,
            style = MaterialTheme.typography.labelLarge,
        )
        Box(
            Modifier
                .offset { IntOffset(position.value.roundToInt(), 0) }
                .padding(4.dp)
                .size(48.dp)
                .clip(RoundedCornerShape(7.dp))
                .background(color)
                .draggable(
                    rememberDraggableState { moved ->
                        scope.launch { position.snapTo((position.value + moved).coerceIn(0f, end)) }
                    },
                    Orientation.Horizontal,
                    onDragStopped = {
                        if (position.value >= end * 0.95f) onSlid()
                        position.animateTo(0f)
                    },
                ),
            contentAlignment = Alignment.Center,
        ) { Picture(R.drawable.ic_chevron_right, Modifier.size(22.dp), WhiteR.colors.surface) }
    }
}
