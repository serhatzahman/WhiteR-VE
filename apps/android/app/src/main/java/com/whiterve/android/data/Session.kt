package com.whiterve.android.data

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.whiterve.android.bridge.AccessToken
import com.whiterve.android.bridge.AlertItem
import com.whiterve.android.bridge.Approval
import com.whiterve.android.bridge.BackupRepository
import com.whiterve.android.bridge.BackupShield
import com.whiterve.android.bridge.Battery
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.Change
import com.whiterve.android.bridge.Cluster
import com.whiterve.android.bridge.ClusterState
import com.whiterve.android.bridge.ConnectedAccount
import com.whiterve.android.bridge.DeletedItem
import com.whiterve.android.bridge.DiskPool
import com.whiterve.android.bridge.DriveAccount
import com.whiterve.android.bridge.Health
import com.whiterve.android.bridge.Host
import com.whiterve.android.bridge.HostCheck
import com.whiterve.android.bridge.Mail
import com.whiterve.android.bridge.NetworkItem
import com.whiterve.android.bridge.Pool
import com.whiterve.android.bridge.PowerUse
import com.whiterve.android.bridge.RecoveryItem
import com.whiterve.android.bridge.Profile
import com.whiterve.android.bridge.Publication
import com.whiterve.android.bridge.Role
import com.whiterve.android.bridge.ServerVersion
import com.whiterve.android.bridge.SharedFolder
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.StoreApp
import com.whiterve.android.bridge.StoreInstallation
import com.whiterve.android.bridge.StoreUpdate
import com.whiterve.android.bridge.Summary
import com.whiterve.android.bridge.Tailnet
import com.whiterve.android.bridge.TaskItem
import com.whiterve.android.bridge.TunnelItem
import com.whiterve.android.bridge.Usage
import com.whiterve.android.bridge.User
import com.whiterve.android.bridge.WorkState
import com.whiterve.android.bridge.WorkloadItem
import java.util.EnumSet
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Something that was asked for. Every part is loaded on its own, because not everybody may see
 * everything, and a part that is missing must not hide the others.
 */
class Part<T : Any> {
    var value by mutableStateOf<T?>(null)
        private set
    var problem by mutableStateOf<String?>(null)
        private set

    fun put(new: T) {
        value = new
        problem = null
    }

    /** What was known before is still better than nothing. */
    fun fail(reason: String) {
        problem = reason
    }

    fun forget() {
        value = null
        problem = null
    }

    fun change(change: (T) -> T) {
        value = value?.let(change)
    }
}

enum class Topic {
    STATE, WORKLOADS, APPROVALS, TASKS, POOLS, HEALTH, ENERGY, TAILNET, TUNNELS, NETWORKS, PUBLICATIONS, TOKENS, REPOSITORIES,
    RECOVERIES, ALERTS, APPS, INSTALLED, APP_UPDATES, USERS, PROVIDER, CONNECTED, FOLDERS, DRIVE_ACCOUNTS, MAIL, BATTERY, VERSION,
    CHECKUP, DISK_POOLS, DELETED, SHIELD;

    companion object {
        val OVERVIEW = setOf(STATE, WORKLOADS, APPROVALS, TASKS, POOLS)
        val NETWORK = setOf(TAILNET, TUNNELS, NETWORKS)
        val MAP = NETWORK + setOf(STATE, WORKLOADS, PUBLICATIONS, HEALTH)
        val BACKUPS = setOf(REPOSITORIES, RECOVERIES, WORKLOADS, DELETED, SHIELD)
        val HOSTS = setOf(STATE, WORKLOADS, HEALTH, ENERGY)

        /** What is different on every host. */
        val HOST = setOf(HEALTH, BATTERY, VERSION, CHECKUP, DISK_POOLS)
    }
}

/** A cluster that someone is logged in to, and what is known about it. */
class Session(
    private val context: Context,
    val cluster: Cluster,
    saved: SavedCluster,
    private val profile: (SavedCluster) -> Profile,
    private val onLoggedOut: () -> Unit,
) {
    /** Addresses can be added while someone is logged in. */
    var saved by mutableStateOf(saved)

    val state = Part<ClusterState>()
    val workloads = Part<List<WorkloadItem>>()
    val approvals = Part<List<Approval>>()
    val tasks = Part<List<TaskItem>>()
    val pools = Part<List<Pool>>()
    val health = Part<Health>()
    val energy = Part<PowerUse>()
    val tailnet = Part<Tailnet>()
    val tunnels = Part<List<TunnelItem>>()
    val networks = Part<List<NetworkItem>>()
    val publications = Part<List<Publication>>()
    val tokens = Part<List<AccessToken>>()
    val repositories = Part<List<BackupRepository>>()
    val recoveries = Part<List<RecoveryItem>>()
    val alerts = Part<List<AlertItem>>()
    val apps = Part<List<StoreApp>>()
    val installed = Part<List<StoreInstallation>>()
    val appUpdates = Part<List<StoreUpdate>>()
    val users = Part<List<User>>()

    /** Who else can let people in, or nothing. */
    val provider = Part<String>()
    val connected = Part<List<ConnectedAccount>>()
    val folders = Part<List<SharedFolder>>()
    val driveAccounts = Part<List<DriveAccount>>()
    val mail = Part<Mail>()
    val battery = Part<Battery>()
    val version = Part<ServerVersion>()
    val check = Part<HostCheck>()
    val diskPools = Part<List<DiskPool>>()
    val deleted = Part<List<DeletedItem>>()
    val shield = Part<BackupShield>()

    /** The host that someone looks at, or `null` for the one that is connected. */
    var host by mutableStateOf<String?>(null)
        private set

    suspend fun lookAt(other: String) {
        host = other
        // What was known is about another one.
        listOf(health, battery, version, check, diskPools).forEach(Part<*>::forget)
        refresh(Topic.HOST)
    }

    /** `null` until the first attempt has ended. */
    var isLive by mutableStateOf<Boolean?>(null)
        private set
    val usage = mutableStateMapOf<UInt, Usage>()
    private val load = mutableStateMapOf<String, Host>()

    /** Load of the cluster in percent, the latest one last. */
    val cpuHistory = mutableStateListOf<Float>()
    val memoryHistory = mutableStateListOf<Float>()

    val canOperate get() = saved.role != Role.READ_ONLY
    val isAdmin get() = saved.role == Role.ADMIN

    /** With their latest load. */
    val hosts: List<Host>
        get() = state.value?.hosts.orEmpty().map { host ->
            val now = load[host.name] ?: return@map host
            host.copy(
                cpuPct = now.cpuPct,
                memoryUsed = now.memoryUsed,
                memoryTotal = now.memoryTotal,
                diskIops = now.diskIops,
            )
        }

    /** The only project that is shown, or `null` for all of them. */
    var project by mutableStateOf<String?>(null)

    val projects: List<String>
        get() = (workloads.value.orEmpty().map { it.project } + saved.projects).filter { it != "*" }.distinct().sorted()

    /** The workloads of the chosen project. */
    val shown: List<WorkloadItem>
        get() = workloads.value.orEmpty().filter { project == null || it.project == project }

    /** Every tag that something has. */
    val tags: List<String>
        get() = workloads.value.orEmpty().flatMap { it.tags }.distinct().sorted()

    fun workload(vmid: UInt) = workloads.value?.find { it.vmid == vmid }

    /** For the widget, `null` as long as it would not be the truth. */
    fun summary(): Summary? {
        val all = workloads.value ?: return null
        val online = hosts.filter { it.online }
        val total = online.sumOf { it.memoryTotal.toLong() }
        return Summary(
            cluster = state.value?.name ?: return null,
            running = all.count { it.status == Status.RUNNING }.toUInt(),
            total = all.size.toUInt(),
            isolated = all.count { it.status == Status.ISOLATED }.toUInt(),
            openApprovals = approvals.value.orEmpty().size.toUInt(),
            cpuPct = online.takeIf { it.isNotEmpty() }?.let { hosts -> hosts.map { it.cpuPct }.average().toFloat() },
            memoryPct = if (total > 0) online.sumOf { it.memoryUsed.toLong() } * 100f / total else null,
        )
    }

    suspend fun refresh(topics: Set<Topic>) = coroutineScope {
        topics.forEach { launch { refresh(it) } }
    }

    private suspend fun refresh(topic: Topic) = when (topic) {
        Topic.STATE -> state.load { state() }
        Topic.WORKLOADS -> workloads.load { workloads() }
        Topic.APPROVALS -> approvals.load { approvals() }
        Topic.TASKS -> tasks.load { tasks() }
        Topic.POOLS -> pools.load { pools(null) }
        Topic.HEALTH -> health.load { health(host) }
        Topic.ENERGY -> energy.load { energy() }
        Topic.TAILNET -> tailnet.load { tailnet(null) }
        Topic.TUNNELS -> tunnels.load { tunnels() }
        Topic.NETWORKS -> networks.load { networks() }
        Topic.PUBLICATIONS -> publications.load { publications() }
        Topic.TOKENS -> tokens.load { tokens() }
        Topic.REPOSITORIES -> repositories.load { repositories() }
        Topic.RECOVERIES -> recoveries.load { recoveries() }
        Topic.ALERTS -> alerts.load { alerts() }
        Topic.APPS -> apps.load { apps() }
        Topic.INSTALLED -> installed.load { installedApps() }
        Topic.APP_UPDATES -> appUpdates.load { appUpdates() }
        Topic.USERS -> users.load { users() }
        Topic.PROVIDER -> provider.load { signInProvider().orEmpty() }
        Topic.CONNECTED -> connected.load { connectedAccounts() }
        Topic.FOLDERS -> folders.load { folders() }
        Topic.DRIVE_ACCOUNTS -> driveAccounts.load { driveAccounts() }
        Topic.MAIL -> mail.load { mail() }
        Topic.BATTERY -> battery.load { battery(host) }
        Topic.VERSION -> version.load { version(host) }
        Topic.CHECKUP -> check.load { hostCheck(host) }
        Topic.DISK_POOLS -> diskPools.load { diskPools(host) }
        Topic.DELETED -> deleted.load { deleted() }
        Topic.SHIELD -> shield.load { backupShield() }
    }

    private suspend fun <T : Any> Part<T>.load(ask: suspend Cluster.() -> T) {
        ask({ put(cluster.ask()) }) { fail(it) }
    }

    /** Asks the cluster something. Whoever is not logged in any more gets to the login. */
    suspend fun ask(question: suspend () -> Unit, onProblem: (String) -> Unit) {
        try {
            question()
        } catch (problem: BridgeException) {
            if (problem is BridgeException.LoggedOut) onLoggedOut()
            onProblem(context.explain(problem))
        }
    }

    /** The phone may be in another network now, where the cluster has another address. */
    suspend fun reconnect() = ask({ cluster.reconnect(profile(saved)) }) {}

    /** Keeps everything up to date for as long as someone is looking. */
    suspend fun follow() = coroutineScope {
        val outdated = Outdated(this)
        launch {
            while (true) {
                delay(5.seconds)
                if (tasks.value.orEmpty().any { it.state == WorkState.RUNNING }) refresh(Topic.TASKS)
            }
        }
        launch {
            while (true) {
                // Not everybody is told about them.
                delay(30.seconds)
                refresh(Topic.APPROVALS)
            }
        }
        while (true) {
            ask({
                cluster.watch().use { feed ->
                    // Only now, so that nothing in between is missed.
                    outdated.add(Topic.OVERVIEW)
                    isLive = true
                    while (true) note(feed.next() ?: break, outdated)
                }
            }) {}
            isLive = false
            delay(3.seconds)
            reconnect()
        }
    }

    /** Several events in a row are one reason to look again. */
    private inner class Outdated(private val scope: CoroutineScope) {
        private val topics = EnumSet.noneOf(Topic::class.java)

        fun add(more: Set<Topic>) = more.forEach { topic ->
            if (topics.add(topic)) {
                scope.launch {
                    delay(200.milliseconds)
                    topics.remove(topic)
                    refresh(topic)
                }
            }
        }
    }

    private fun note(change: Change, outdated: Outdated) {
        when (change) {
            is Change.Load -> {
                change.hosts.forEach { load[it.name] = it }
                usage.keys.retainAll(change.usage.map { it.vmid }.toSet())
                change.usage.forEach { usage[it.vmid] = it }
                if (change.hosts.isNotEmpty()) {
                    val total = change.hosts.sumOf { it.memoryTotal.toLong() }.coerceAtLeast(1)
                    cpuHistory += change.hosts.map { it.cpuPct }.average().toFloat()
                    memoryHistory += change.hosts.sumOf { it.memoryUsed.toLong() } * 100f / total
                    for (history in listOf(cpuHistory, memoryHistory)) {
                        if (history.size > HISTORY) history.removeRange(0, history.size - HISTORY)
                    }
                }
            }
            is Change.Status -> {
                workloads.change { all ->
                    all.map { if (it.vmid == change.vmid) it.copy(status = change.status) else it }
                }
                outdated.add(setOf(Topic.WORKLOADS))
            }
            is Change.Workloads -> outdated.add(setOf(Topic.WORKLOADS, Topic.STATE, Topic.POOLS))
            is Change.Approvals -> outdated.add(setOf(Topic.APPROVALS))
            is Change.Alert -> outdated.add(setOf(Topic.STATE))
            is Change.Audit -> outdated.add(setOf(Topic.TASKS))
        }
    }

    private companion object {
        /** Points of the graph, one for every snapshot. */
        const val HISTORY = 60
    }
}
