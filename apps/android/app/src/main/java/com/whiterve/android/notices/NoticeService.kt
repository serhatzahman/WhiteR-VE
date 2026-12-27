package com.whiterve.android.notices

import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import com.whiterve.android.WhiteRApplication
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.resume
import com.whiterve.android.data.NoticeMode
import com.whiterve.android.data.SavedAccess
import com.whiterve.android.data.SavedCluster
import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch

/** Always has a question open at every cluster, which answers as soon as something happens. */
class NoticeService : Service() {
    private val app get() = application as WhiteRApplication
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private var clusters = emptyList<Pair<SavedCluster, SavedAccess>>()
    private var listening: Job? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val wanted = app.listening.clusters(NoticeMode.ALWAYS)
        val kind = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE else 0
        ServiceCompat.startForeground(this, Messages.SERVICE, Messages(this).listening(wanted.map { it.first.name }), kind)
        if (wanted.isEmpty()) {
            stopSelf()
        } else if (wanted != clusters) {
            clusters = wanted
            listening?.cancel()
            listening = scope.launch {
                // What was open in the old network does not answer any more.
                networks().collectLatest { network ->
                    if (network != null) wanted.forEach { (cluster, access) -> launch { listen(cluster, access) } }
                }
            }
        }
        return START_STICKY
    }

    override fun onDestroy() = scope.cancel()

    private suspend fun listen(cluster: SavedCluster, access: SavedAccess) {
        var pause = SHORTEST_PAUSE
        while (true) {
            try {
                resume(cluster.profile(app.vault.tunnel(cluster.name)), access.token).use { open ->
                    while (true) {
                        app.listening.hear(cluster.name, open, WAIT_SECS)
                        // Until the next question is on its way. After that, the phone may sleep.
                        stayAwake()
                        pause = SHORTEST_PAUSE
                    }
                }
            } catch (problem: BridgeException) {
                if (problem is BridgeException.LoggedOut) {
                    app.listening.lose(cluster.name)
                    return
                }
            }
            delay(pause)
            pause = (pause * 2).coerceAtMost(LONGEST_PAUSE)
        }
    }

    private fun stayAwake() = getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "whiter:notices")
        .acquire(2.seconds.inWholeMilliseconds)

    /** The network that everything uses, or `null` if there is none. */
    private fun networks(): Flow<Network?> = callbackFlow {
        val manager = getSystemService(ConnectivityManager::class.java)
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                trySend(network)
            }

            override fun onLost(network: Network) {
                trySend(null)
            }
        }
        manager.registerDefaultNetworkCallback(callback)
        awaitClose { manager.unregisterNetworkCallback(callback) }
    }.conflate().distinctUntilChanged()

    companion object {
        /** Providers of mobile networks forget connections that are quiet for longer. */
        private const val WAIT_SECS = 120u
        private val SHORTEST_PAUSE = 5.seconds
        private val LONGEST_PAUSE = 5.minutes

        fun apply(context: Context, isWanted: Boolean) {
            val service = Intent(context, NoticeService::class.java)
            if (!isWanted) {
                context.stopService(service)
                return
            }
            try {
                ContextCompat.startForegroundService(context, service)
            } catch (problem: IllegalStateException) {
                // Not allowed from the background until someone has permitted it. The app starts it again.
                Log.i("whiter", "cannot listen for notices now", problem)
            }
        }
    }
}

/** Goes on listening after the phone has started, or after an update of the app. */
class StartReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED || intent.action == Intent.ACTION_MY_PACKAGE_REPLACED) {
            (context.applicationContext as WhiteRApplication).listening.apply()
        }
    }
}
