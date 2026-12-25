package com.whiterve.android

import android.app.Application
import android.net.Uri
import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.ActionWatcher
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.Cluster
import com.whiterve.android.bridge.NewWorkload
import com.whiterve.android.bridge.logIn
import com.whiterve.android.bridge.resume
import com.whiterve.android.data.Preferences
import com.whiterve.android.data.SavedCluster
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.data.explain
import com.whiterve.android.ui.Draft
import com.whiterve.android.ui.Guard
import com.whiterve.android.ui.Tab
import com.whiterve.android.ui.console.ConsoleSession
import com.whiterve.android.widget.Snapshot
import com.whiterve.android.widget.SnapshotStore
import java.io.IOException
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

sealed interface Phase {
    data object Starting : Phase
    data object LoggedOut : Phase

    /** Someone has to show a fingerprint or face. */
    data class Locked(val cluster: SavedCluster) : Phase
    data class Unreachable(val cluster: SavedCluster, val reason: String) : Phase
    data class NeedsPassword(val session: Session) : Phase
    data class Ready(val session: Session) : Phase
}

/** What covers the tabs. */
sealed interface Page {
    data class Workload(val vmid: UInt) : Page
    data object Create : Page
}

sealed interface Progress {
    data class Working(val share: Float?) : Progress
    data object AwaitsApproval : Progress
    data class Done(val answer: String?) : Progress
    data class Failed(val reason: String) : Progress
}

/** Something that this phone has begun. */
class Job(val title: String) {
    var progress by mutableStateOf<Progress>(Progress.Working(null))
}

class AppModel(application: Application) : AndroidViewModel(application) {
    private val app = application as WhiteRApplication
    private val store = app.preferences
    val vault = app.vault

    val preferences = store.state
    var phase by mutableStateOf<Phase>(Phase.Starting)
        private set

    /** Why someone sees the login. */
    @get:StringRes
    var notice by mutableStateOf<Int?>(null)
        private set
    var tab by mutableStateOf(Tab.OVERVIEW)
    var page by mutableStateOf<Page?>(null)
    var console by mutableStateOf<ConsoleSession?>(null)
        private set
    val jobs = mutableStateListOf<Job>()
    var draft: Draft? = null

    init {
        start()
    }

    fun change(change: (Preferences) -> Preferences) = store.change(change)

    /** Continues where someone has stopped. */
    fun start() {
        val cluster = store.state.value.cluster
        if (cluster == null || !vault.has(cluster.name)) {
            phase = Phase.LoggedOut
            return
        }
        if (vault.isLocked(cluster.name)) {
            phase = Phase.Locked(cluster)
            return
        }
        val token = vault.readOpen(cluster.name)
        if (token == null) phase = Phase.LoggedOut else open(cluster, token)
    }

    fun unlock(cluster: SavedCluster, guard: Guard) = viewModelScope.launch {
        val cipher = vault.cipherToRead(cluster.name)
        if (cipher == null) {
            // The key ends as soon as someone adds a fingerprint, who could be anybody.
            vault.forget(cluster.name)
            leave(R.string.lock_invalid)
            return@launch
        }
        val token = guard.unlock(cipher)?.let { vault.read(cluster.name, it) } ?: return@launch
        open(cluster, token)
    }

    private fun open(cluster: SavedCluster, token: String) {
        phase = Phase.Starting
        viewModelScope.launch {
            phase = try {
                Phase.Ready(session(resume(profile(cluster), token), cluster))
            } catch (problem: BridgeException) {
                Phase.Unreachable(cluster, app.explain(problem))
            }
        }
    }

    private fun profile(cluster: SavedCluster) = cluster.profile(vault.tunnel(cluster.name))

    private fun session(cluster: Cluster, saved: SavedCluster) = Session(app, cluster, saved, ::profile) {
        vault.forget(saved.name)
        leave(R.string.login_lost)
    }

    /** Throws whatever the bridge says about it. */
    suspend fun logIn(
        cluster: SavedCluster,
        tunnel: String?,
        password: String,
        code: String?,
        remember: Boolean,
        guard: Guard,
    ) {
        val login = logIn(cluster.profile(tunnel), cluster.username, password, code)
        val saved = cluster.with(login.user)
        store.change { it.with(saved) }
        vault.forget(saved.name)
        vault.saveTunnel(saved.name, tunnel)
        if (remember && !login.user.mustChangePassword) remember(saved.name, login.token, guard)
        notice = null
        val session = session(login.cluster, saved)
        phase = if (login.user.mustChangePassword) Phase.NeedsPassword(session) else Phase.Ready(session)
    }

    private suspend fun remember(cluster: String, token: String, guard: Guard): Boolean {
        val isLocked = store.state.value.isLocked
        val cipher = vault.cipherToSave(isLocked)
        val ready = (if (isLocked) guard.unlock(cipher) else cipher) ?: return false
        withContext(Dispatchers.Default) { vault.save(cluster, token, ready, isLocked) }
        return true
    }

    /** Needs a fingerprint or face, whether it is switched on or off. */
    fun setLocked(session: Session, locked: Boolean, guard: Guard) = viewModelScope.launch {
        val name = session.saved.name
        val reading = vault.cipherToRead(name) ?: return@launch
        val token = (if (vault.isLocked(name)) guard.unlock(reading) else reading)?.let { vault.read(name, it) }
        if (token == null) return@launch
        store.change { it.copy(isLocked = locked) }
        // Otherwise nothing has changed.
        if (!remember(name, token, guard)) store.change { it.copy(isLocked = !locked) }
    }

    /** `null` if it has worked, and then someone has to log in again. */
    suspend fun changePassword(session: Session, old: String, new: String): String? {
        var problem: String? = null
        session.ask({ session.cluster.changePassword(old, new) }) { problem = it }
        if (problem == null) {
            vault.forget(session.saved.name)
            leave(R.string.password_changed)
        }
        return problem
    }

    fun logOut() {
        store.state.value.current?.let(vault::forget)
        SnapshotStore(app).clear()
        leave(null)
    }

    fun forget(cluster: String) {
        vault.forget(cluster)
        vault.saveTunnel(cluster, null)
        store.change { it.without(cluster) }
    }

    fun switchTo(cluster: String) {
        leave(null)
        store.change { it.copy(current = cluster) }
        start()
    }

    fun addCluster() {
        leave(null)
        store.change { it.copy(current = null) }
    }

    private fun leave(@StringRes why: Int?) {
        closeConsole()
        jobs.clear()
        page = null
        notice = why
        phase = Phase.LoggedOut
    }

    fun run(session: Session, title: String, action: Action, topics: Set<Topic> = Topic.OVERVIEW) =
        launchJob(session, title, topics) { session.cluster.run(action, it) }

    /** From then on, the cluster can be reached through the tunnel wherever the phone is. */
    fun joinTunnel(session: Session, title: String, tunnel: String, device: String, publicAddress: String) =
        launchJob(session, title, setOf(Topic.TUNNELS)) {
            val access = session.cluster.joinTunnel(tunnel, device, publicAddress)
            val saved = session.saved.run { copy(addresses = (addresses + access.address).distinct()) }
            vault.saveTunnel(saved.name, access.configuration)
            store.change { it.with(saved) }
            session.saved = saved
            session.reconnect()
            null
        }

    /** What was filled in is still there after a refusal. */
    fun create(session: Session, title: String, workload: NewWorkload, filledIn: Draft) {
        draft = null
        launchJob(session, title, Topic.OVERVIEW, onFailure = { draft = draft ?: filledIn }) {
            session.cluster.create(workload, it)
            null
        }
    }

    private fun launchJob(
        session: Session,
        title: String,
        topics: Set<Topic>,
        onFailure: () -> Unit = {},
        work: suspend (ActionWatcher) -> String?,
    ) = viewModelScope.launch {
        val job = Job(title)
        jobs.add(0, job)
        val watcher = object : ActionWatcher {
            override fun working(share: Float?) {
                job.progress = Progress.Working(share)
            }

            override fun awaitsApproval() {
                job.progress = Progress.AwaitsApproval
            }
        }
        session.ask({ job.progress = Progress.Done(work(watcher)) }) {
            job.progress = Progress.Failed(it)
            onFailure()
        }
        session.refresh(topics + Topic.TASKS)
        // Whatever has more to say stays until someone has read it.
        if (job.progress == Progress.Done(null)) {
            delay(4.seconds)
            jobs.remove(job)
        }
    }

    fun answer(session: Session, id: String, approved: Boolean, onProblem: (String) -> Unit) = viewModelScope.launch {
        session.ask({
            if (approved) session.cluster.approve(id) else session.cluster.deny(id)
        }, onProblem)
        session.refresh(setOf(Topic.APPROVALS))
    }

    /** Returns whether the file was written. */
    suspend fun write(file: Uri, content: ByteArray): Boolean = withContext(Dispatchers.IO) {
        try {
            val out = app.contentResolver.openOutputStream(file, "wt") ?: return@withContext false
            out.use { it.write(content) }
            true
        } catch (_: IOException) {
            false
        }
    }

    fun openConsole(make: (kotlinx.coroutines.CoroutineScope) -> ConsoleSession) {
        closeConsole()
        console = make(viewModelScope)
    }

    fun closeConsole() {
        console?.close()
        console = null
    }

    /** So that the widget knows at least as much as someone has just seen. */
    fun saveSnapshot() {
        val session = (phase as? Phase.Ready)?.session ?: return
        val summary = session.summary() ?: return
        SnapshotStore(app).save(Snapshot.of(session.saved.name, summary, System.currentTimeMillis()))
    }

    override fun onCleared() = closeConsole()
}
