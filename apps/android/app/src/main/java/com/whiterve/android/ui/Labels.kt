package com.whiterve.android.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic

private const val MOST_TAGS = 16
private const val MOST_CHARS = 32

/** Tags may contain spaces, so only commas and lines separate them. */
fun readTags(text: String): List<String> = text.split(',', '\n').map(String::trim).filter(String::isNotEmpty).distinct()

/** The server has the same rules. */
fun areTags(tags: List<String>): Boolean = tags.size <= MOST_TAGS && tags.all { tag ->
    tag.length <= MOST_CHARS && tag.first().isLetterOrDigit() && tag.last().isLetterOrDigit() &&
        tag.all { it.isLetterOrDigit() || it in " ._-" }
}

/** One tag at most. Another tap shows everything again. */
@Composable
fun TagFilter(tags: List<String>, chosen: String?, onChoose: (String?) -> Unit) =
    Row(Modifier.horizontalScroll(rememberScrollState()), Arrangement.spacedBy(8.dp)) {
        tags.forEach { tag -> Pick(tag, tag == chosen) { onChoose(tag.takeIf { it != chosen }) } }
    }

/** What people have noted about a workload. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
fun LabelsCard(model: AppModel, session: Session, workload: WorkloadItem) {
    var isEditing by rememberSaveable { mutableStateOf(false) }
    Card(
        title = stringResource(R.string.labels),
        right = {
            if (session.canOperate) Tool(R.drawable.ic_pencil, stringResource(R.string.labels), Modifier.slim()) { isEditing = true }
        },
    ) {
        if (workload.tags.isEmpty() && workload.notes.isEmpty()) Muted(stringResource(R.string.labels_empty))
        if (workload.tags.isNotEmpty()) {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                workload.tags.forEach { Badge(it) }
            }
        }
        if (workload.notes.isNotEmpty()) {
            Text(
                workload.notes,
                Modifier.padding(top = if (workload.tags.isEmpty()) 0.dp else 10.dp),
                style = MaterialTheme.typography.bodyMedium,
            )
        }
    }
    if (isEditing) LabelsQuestion(model, session, workload) { isEditing = false }
}

@Composable
private fun LabelsQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
    var text by rememberSaveable { mutableStateOf(workload.tags.joinToString()) }
    var notes by rememberSaveable { mutableStateOf(workload.notes) }
    val tags = readTags(text)
    val isRight = areTags(tags)
    val title = stringResource(R.string.job_labels, workload.name)
    val known = session.tags.take(12)
    Question(title, stringResource(R.string.save), onClose, canConfirm = isRight, onConfirm = {
        model.run(session, title, Action.SetLabels(workload.vmid, tags, notes.trimEnd()), setOf(Topic.WORKLOADS))
        onClose()
    }) {
        Field(
            stringResource(R.string.tags),
            text,
            hint = if (known.isEmpty()) stringResource(R.string.tags_hint) else stringResource(R.string.tags_known, known.joinToString()),
            problem = stringResource(R.string.tags_wrong).takeIf { !isRight },
        ) { text = it }
        Field(stringResource(R.string.notes), notes, hint = stringResource(R.string.notes_hint), lines = 4) { notes = it }
    }
}

/** What can be done with everything that has a tag. */
enum class Together { STOP, SNAPSHOT, BACKUP }

/** For all that are shown while someone looks at one tag. */
@Composable
fun TogetherMenu(model: AppModel, session: Session, tag: String, workloads: List<WorkloadItem>) {
    val own = workloads.filter { !it.isTemplate }
    if (!session.canOperate || own.isEmpty()) return
    var asked by rememberSaveable { mutableStateOf<Together?>(null) }
    val start = stringResource(R.string.many_start, tag)
    val idle = own.filter { it.canStart }
    val busy = own.filter { it.isRunning }
    val choices = listOfNotNull(
        Choice(stringResource(R.string.start), R.drawable.ic_play) {
            model.runEach(session, start, idle.map { it.name to Action.Start(it.vmid) })
        }.takeIf { idle.isNotEmpty() },
        Choice(stringResource(R.string.stop), R.drawable.ic_power) { asked = Together.STOP }.takeIf { busy.isNotEmpty() },
        Choice(stringResource(R.string.snapshot_take), R.drawable.ic_camera) { asked = Together.SNAPSHOT },
        Choice(stringResource(R.string.back_up), R.drawable.ic_archive) { asked = Together.BACKUP },
    )
    More(stringResource(R.string.many_with, tag), listOf(choices), Modifier.slim())
    val onClose = { asked = null }
    when (asked) {
        Together.STOP -> StopTogether(model, session, tag, busy, onClose)
        Together.SNAPSHOT -> SnapshotTogether(model, session, tag, own, onClose)
        Together.BACKUP -> BackupTogether(model, session, tag, own, onClose)
        null -> {}
    }
}

@Composable
private fun StopTogether(model: AppModel, session: Session, tag: String, workloads: List<WorkloadItem>, onClose: () -> Unit) {
    val title = stringResource(R.string.many_stop, tag)
    val confirm = rememberConfirmation()
    Question(title, stringResource(R.string.stop), onClose, isDangerous = true, onConfirm = {
        confirm(title) {
            model.runEach(session, title, workloads.map { it.name to Action.Stop(it.vmid, false) })
            onClose()
        }
    }) { Text(stringResource(R.string.many_stop_note, workloads.joinToString { it.name }), style = MaterialTheme.typography.bodyMedium) }
}

@Composable
private fun SnapshotTogether(model: AppModel, session: Session, tag: String, workloads: List<WorkloadItem>, onClose: () -> Unit) {
    val title = stringResource(R.string.many_snapshot, tag)
    Question(title, stringResource(R.string.snapshot_take), onClose, onConfirm = {
        model.runEach(session, title, workloads.map { it.name to Action.Snapshot(it.vmid, null, "") })
        onClose()
    }) {
        Text(workloads.joinToString { it.name }, style = MaterialTheme.typography.bodyMedium)
        Muted(stringResource(R.string.many_one_by_one))
    }
}

@Composable
private fun BackupTogether(model: AppModel, session: Session, tag: String, workloads: List<WorkloadItem>, onClose: () -> Unit) {
    LaunchedEffect(session) { session.refresh(setOf(Topic.REPOSITORIES)) }
    val repositories = session.repositories.value.orEmpty().filter { it.available != false }
    var chosen by rememberSaveable { mutableStateOf<String?>(null) }
    val repository = chosen ?: repositories.singleOrNull()?.name
    val title = stringResource(R.string.many_back_up, tag)
    Question(title, stringResource(R.string.back_up), onClose, canConfirm = repository != null, onConfirm = {
        if (repository != null) {
            model.runEach(session, title, workloads.map { it.name to Action.BackUp(it.vmid, repository, false) }, setOf(Topic.REPOSITORIES))
            onClose()
        }
    }) {
        Text(workloads.joinToString { it.name }, style = MaterialTheme.typography.bodyMedium)
        Muted(stringResource(R.string.many_one_by_one))
        if (session.repositories.value?.isEmpty() == true) Trouble(stringResource(R.string.repositories_empty))
        Trouble(session.repositories.problem)
        Chooser(stringResource(R.string.repository), repositories.map { it.name to it.name }, repository) { chosen = it }
    }
}
