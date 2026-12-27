package com.whiterve.android.notices

import android.content.Context
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import com.whiterve.android.WhiteRApplication
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.resume
import com.whiterve.android.data.NoticeMode
import java.time.Duration

/** Asks every cluster now and then whether something has happened. */
class NoticeWorker(context: Context, parameters: WorkerParameters) : CoroutineWorker(context, parameters) {
    override suspend fun doWork(): Result {
        val app = applicationContext as WhiteRApplication
        app.listening.clusters(NoticeMode.SOMETIMES, NoticeMode.ALWAYS).forEach { (cluster, access) ->
            try {
                resume(cluster.profile(app.vault.tunnel(cluster.name)), access.token).use { app.listening.hear(cluster.name, it, 0u) }
            } catch (problem: BridgeException) {
                // Whatever cannot be reached now is asked again the next time.
                if (problem is BridgeException.LoggedOut) app.listening.lose(cluster.name)
            }
        }
        // Android may have ended the service.
        NoticeService.apply(app, app.listening.clusters(NoticeMode.ALWAYS).isNotEmpty())
        return Result.success()
    }

    companion object {
        private const val NAME = "notices"

        fun schedule(context: Context) {
            val online = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()
            // The shortest time that Android allows.
            val request = PeriodicWorkRequestBuilder<NoticeWorker>(Duration.ofMinutes(15)).setConstraints(online).build()
            WorkManager.getInstance(context).enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.KEEP, request)
        }

        fun cancel(context: Context) {
            WorkManager.getInstance(context).cancelUniqueWork(NAME)
        }
    }
}
