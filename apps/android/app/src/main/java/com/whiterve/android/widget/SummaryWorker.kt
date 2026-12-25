package com.whiterve.android.widget

import android.content.Context
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import com.whiterve.android.WhiteRApplication
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.resume
import java.time.Duration

/** Asks the cluster for the numbers of the widget. */
class SummaryWorker(context: Context, parameters: WorkerParameters) : CoroutineWorker(context, parameters) {
    override suspend fun doWork(): Result {
        val app = applicationContext as WhiteRApplication
        val cluster = app.preferences.state.value.cluster
        // A login that is locked stays locked, and the widget shows what the app has seen last.
        val token = cluster?.let { app.vault.readOpen(it.name) } ?: return Result.success()
        val result = try {
            resume(cluster.profile(app.vault.tunnel(cluster.name)), token).use { open ->
                val snapshot = Snapshot.of(cluster.name, open.summary(), System.currentTimeMillis())
                SnapshotStore(app).save(snapshot)
            }
            Result.success()
        } catch (_: BridgeException) {
            // The time in the widget shows how old it is.
            Result.success()
        }
        OverviewWidget.refresh(app)
        return result
    }

    companion object {
        private const val REGULAR = "widget"
        private const val NOW = "widget-now"
        private val online = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()

        fun schedule(context: Context) {
            // The shortest time that Android allows.
            val request = PeriodicWorkRequestBuilder<SummaryWorker>(Duration.ofMinutes(15)).setConstraints(online).build()
            WorkManager.getInstance(context).enqueueUniquePeriodicWork(REGULAR, ExistingPeriodicWorkPolicy.UPDATE, request)
        }

        fun runNow(context: Context) {
            val request = OneTimeWorkRequestBuilder<SummaryWorker>().setConstraints(online).build()
            WorkManager.getInstance(context).enqueueUniqueWork(NOW, ExistingWorkPolicy.KEEP, request)
        }

        fun cancel(context: Context) {
            WorkManager.getInstance(context).cancelUniqueWork(REGULAR)
        }
    }
}
