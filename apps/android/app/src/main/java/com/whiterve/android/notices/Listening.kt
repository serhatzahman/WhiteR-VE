package com.whiterve.android.notices

import android.content.Context
import android.os.Build
import androidx.core.content.edit
import com.whiterve.android.WhiteRApplication
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.Cluster
import com.whiterve.android.bridge.NoticeItem
import com.whiterve.android.bridge.News
import com.whiterve.android.bridge.resume
import com.whiterve.android.data.NoticeMode
import com.whiterve.android.data.SavedCluster
import com.whiterve.android.data.SavedAccess
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** What of an answer nobody has heard yet, if `known` is the number of the last notice that someone has. */
fun unheard(news: News, known: Long): List<NoticeItem> {
    // The numbers begin again with a new installation of the cluster.
    val isOther = news.last.toLong() < known
    return news.notices.filter { isOther || it.id.toLong() > known }
}

/** Hears about problems while the app is closed, with an access that opens nothing else. */
class Listening(private val app: WhiteRApplication) {
    private val file = app.getSharedPreferences("notices", Context.MODE_PRIVATE)
    private val messages = Messages(app)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    /** Whoever asks regularly and whoever listens all the time may hear the same. */
    private val delivery = Mutex()

    /** Clusters that can be listened to, and how. */
    fun clusters(vararg modes: NoticeMode): List<Pair<SavedCluster, SavedAccess>> {
        val preferences = app.preferences.state.value
        return preferences.clusters
            .filter { preferences.notices(it.name) in modes }
            .mapNotNull { cluster -> app.vault.access(cluster.name)?.let { cluster to it } }
    }

    /** Throws whatever the bridge says about it. */
    suspend fun begin(cluster: String, open: Cluster) {
        // What has happened before is no news.
        val last = open.notices(0u, 0u).last.toLong()
        val access = open.listen(Build.MODEL)
        app.vault.saveAccess(cluster, SavedAccess(access.id, access.token))
        if (!file.contains(cluster)) file.edit { putLong(cluster, last) }
    }

    /** The cluster forgets the access as well, if it can be reached now. */
    fun end(cluster: SavedCluster) {
        val access = app.vault.access(cluster.name)
        val profile = cluster.profile(app.vault.tunnel(cluster.name))
        app.vault.saveAccess(cluster.name, null)
        file.edit { remove(cluster.name) }
        apply()
        if (access == null) return
        scope.launch {
            try {
                resume(profile, access.token).use { it.stopListening(access.id) }
            } catch (_: BridgeException) {
                // It ends by itself after a year, and administrators see it in the list of accesses.
            }
        }
    }

    /** The access does not work any more, for example because someone has changed the password. */
    fun lose(cluster: String) {
        app.vault.saveAccess(cluster, null)
        messages.lost(cluster)
        apply()
    }

    /** Waits for something new for up to `wait` seconds and tells it. */
    suspend fun hear(cluster: String, open: Cluster, wait: UInt) {
        val news = open.notices(file.getLong(cluster, 0).toULong(), wait)
        delivery.withLock {
            // Someone has switched it off in the meantime.
            if (!file.contains(cluster)) return
            val known = file.getLong(cluster, 0)
            messages.show(cluster, unheard(news, known))
            if (news.last.toLong() != known) file.edit { putLong(cluster, news.last.toLong()) }
        }
    }

    /** Starts and stops what is needed for the current settings. */
    fun apply() {
        // It also looks after what was missed while the phone was in a deep sleep.
        if (clusters(NoticeMode.SOMETIMES, NoticeMode.ALWAYS).isEmpty()) NoticeWorker.cancel(app) else NoticeWorker.schedule(app)
        NoticeService.apply(app, clusters(NoticeMode.ALWAYS).isNotEmpty())
    }
}
