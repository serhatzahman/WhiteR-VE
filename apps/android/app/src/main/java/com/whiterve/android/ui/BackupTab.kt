package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.BackupRepository
import com.whiterve.android.bridge.BackupSet
import com.whiterve.android.bridge.Status
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

@Composable
fun BackupTab(model: AppModel, session: Session) {
    var chosen by rememberSaveable { mutableStateOf<String?>(null) }
    val repositories = session.repositories.value
    val repository = repositories?.run { find { it.name == chosen } ?: firstOrNull() }
    Refreshed(session, Topic.BACKUPS) {
        item(key = "head") {
            val about = repositories?.takeIf { it.isNotEmpty() }?.let { "${stringResource(R.string.repositories)}: ${it.size}" }
            PageHead(stringResource(R.string.tab_backup), about)
        }
        val recoveries = session.recoveries.value.orEmpty()
        if (recoveries.isNotEmpty()) item(key = "recoveries") { RecoveriesCard(session) }
        item(key = "shield") { ShieldCard(session) }
        item(key = "repository") {
            Card(title = stringResource(R.string.repositories)) {
                Trouble(session.repositories.problem)
                when {
                    repositories == null -> if (session.repositories.problem == null) Muted(stringResource(R.string.loading))
                    repository == null -> Muted(stringResource(R.string.repositories_empty))
                    else -> {
                        if (repositories.size > 1) {
                            Segments(repositories.map { it.name to it.name }, repository.name, Modifier.padding(bottom = 12.dp)) { chosen = it }
                        }
                        RepositoryFacts(repository)
                    }
                }
            }
        }
        if (repository != null) item(key = "sets") { SetsCard(model, session, repository) }
        if (session.canOperate) item(key = "rescue") { RescueCard(model, session) }
        if (session.deleted.value.orEmpty().isNotEmpty()) item(key = "bin") { BinCard(model, session) }
    }
}

@Composable
private fun RepositoryFacts(repository: BackupRepository) = Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
    val isMissing = repository.available == false
    val total = repository.total?.toLong() ?: 0
    val free = repository.free?.toLong() ?: 0
    if (!isMissing && total > 0) {
        val share = (total - free).toFloat() / total
        Measure(repository.name, "${formatBytes(total - free)} / ${formatBytes(total)}", share, Modifier.padding(bottom = 8.dp))
    }
    if (isMissing) Condition(stringResource(R.string.repository_missing), WhiteR.colors.err, Modifier.padding(bottom = 6.dp))
    Fact(stringResource(R.string.path), repository.path, isCode = true)
    if (repository.immutable) {
        Fact(stringResource(R.string.protection), stringResource(R.string.protection_days, repository.protectDays.toInt()))
    }
}

/** What is in a repository, with the latest point of everything. */
@Composable
private fun SetsCard(model: AppModel, session: Session, repository: BackupRepository) = Card(title = stringResource(R.string.backups)) {
    var sets by remember(repository.name) { mutableStateOf<List<BackupSet>?>(null) }
    var problem by remember(repository.name) { mutableStateOf<String?>(null) }
    // Again after every snapshot.
    LaunchedEffect(repository.name, session.repositories.value) {
        session.ask({
            sets = session.cluster.backups(repository.name)
            problem = null
        }) { problem = it }
    }
    Trouble(problem)
    val shown = sets.orEmpty().filter { (session.project == null || it.project == session.project) && it.points.isNotEmpty() }
    if (shown.isEmpty() && problem == null) Muted(stringResource(if (sets == null) R.string.loading else R.string.backups_empty))
    shown.forEachIndexed { index, set ->
        if (index > 0) Line()
        PointEntry(model, session, set, set.points.last(), "${set.vmid} ${set.name}")
    }
}

/** What runs from a backup right now. */
@Composable
private fun RecoveriesCard(session: Session) = Card(title = stringResource(R.string.recoveries)) {
    session.recoveries.value.orEmpty().forEachIndexed { index, recovery ->
        if (index > 0) Line()
        Entry(
            "${recovery.vmid} ${recovery.name}",
            detail = "${recovery.purpose}, ${recovery.repository}",
            left = { Dot(if (recovery.error == null) WhiteR.colors.ok else WhiteR.colors.err) },
        )
        Trouble(recovery.error)
    }
}

@Composable
private fun RescueCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.rescue)) {
    var isAsking by rememberSaveable { mutableStateOf(false) }
    Muted(stringResource(R.string.rescue_note), Modifier.padding(bottom = 10.dp))
    val stopped = session.shown.filter { it.isVm && it.status == Status.STOPPED && !it.isTemplate }
    if (stopped.isEmpty()) {
        Muted(stringResource(R.string.rescue_nothing))
    } else {
        Secondary(stringResource(R.string.rescue_choose), icon = R.drawable.ic_life_buoy) { isAsking = true }
    }
    if (isAsking) RescueQuestion(model, session, stopped) { isAsking = false }
}
