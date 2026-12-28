package com.whiterve.android.notices

import android.Manifest
import android.app.Notification
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.annotation.StringRes
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import com.whiterve.android.MainActivity
import com.whiterve.android.R
import com.whiterve.android.bridge.Happening
import com.whiterve.android.bridge.Metric
import com.whiterve.android.bridge.NoticeItem
import com.whiterve.android.bridge.Urgency
import com.whiterve.android.ui.askedAction
import com.whiterve.android.ui.formatPercent
import java.time.DateTimeException
import java.time.Duration
import java.time.Instant
import java.time.OffsetDateTime

/** Good news about something takes the place of the bad news about it. */
fun subject(notice: NoticeItem): String = when (val what = notice.what) {
    is Happening.Alert -> "alert/${what.host}/${what.metric}"
    is Happening.AlertOver -> "alert/${what.host}/${what.metric}"
    is Happening.HostLost -> "host/${what.host}"
    is Happening.HostBack -> "host/${what.host}"
    is Happening.PowerLost -> "power/${what.host}"
    is Happening.PoweringOff -> "power/${what.host}"
    is Happening.PowerBack -> "power/${what.host}"
    is Happening.UpdateAvailable -> "version"
    is Happening.StorageLost -> "pool/${what.host}/${what.pool}"
    is Happening.StorageBack -> "pool/${what.host}/${what.pool}"
    is Happening.StorageFilling -> "filling/${what.host}/${what.pool}"
    is Happening.WorkloadDown -> "workload/${what.vmid}"
    is Happening.AppUpdate -> "app/${what.vmid}"
    is Happening.UpdateUndone -> "app/${what.vmid}"
    is Happening.ApprovalWaiting -> "approval/${what.ticket}"
    else -> "notice/${notice.id}"
}

/** The latest one about everything, the oldest first, and not more than anybody would read. */
fun worthTelling(notices: List<NoticeItem>): List<NoticeItem> =
    notices.associateBy(::subject).values.sortedBy { it.id }.takeLast(MOST)

private const val MOST = 15

private fun instant(utc: String): Instant? = try {
    OffsetDateTime.parse(utc).toInstant()
} catch (_: DateTimeException) {
    null
}

private enum class Channel(val id: String, @param:StringRes val label: Int, val importance: Int) {
    CRITICAL("critical", R.string.notices_critical, NotificationManagerCompat.IMPORTANCE_HIGH),
    WARNING("warning", R.string.notices_warning, NotificationManagerCompat.IMPORTANCE_DEFAULT),
    GOOD("good", R.string.notices_good, NotificationManagerCompat.IMPORTANCE_LOW),
    SERVICE("service", R.string.notices_service, NotificationManagerCompat.IMPORTANCE_MIN),
}

/** Shows what has happened in the language of the app, which older phones only know inside of it. */
class Messages(context: Context) {
    private val context = ContextCompat.getContextForLanguage(context)
    private val manager = NotificationManagerCompat.from(context)

    /** They are renamed if the language has changed. */
    private fun prepare() = manager.createNotificationChannelsCompat(
        Channel.entries.map { NotificationChannelCompat.Builder(it.id, it.importance).setName(context.getString(it.label)).build() },
    )

    private fun builder(channel: Channel, icon: Int, cluster: String?): NotificationCompat.Builder {
        val open = Intent(context, MainActivity::class.java)
            .setAction(Intent.ACTION_VIEW)
            .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            .putExtra(MainActivity.CLUSTER, cluster)
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        return NotificationCompat.Builder(context, channel.id)
            .setSmallIcon(icon)
            .setContentIntent(PendingIntent.getActivity(context, cluster.hashCode(), open, flags))
    }

    private fun post(tag: String?, id: Int, notification: Notification) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        manager.notify(tag, id, notification)
    }

    fun show(cluster: String, notices: List<NoticeItem>) {
        if (notices.isEmpty()) return
        prepare()
        worthTelling(notices).forEach { notice ->
            val (channel, icon) = when (notice.urgency) {
                Urgency.CRITICAL -> Channel.CRITICAL to R.drawable.ic_triangle_alert
                Urgency.WARNING -> Channel.WARNING to R.drawable.ic_bell
                Urgency.GOOD -> Channel.GOOD to R.drawable.ic_circle_check
            }
            val (title, detail) = describe(notice.what)
            val builder = builder(channel, icon, cluster)
                .setContentTitle(title)
                .setSubText(cluster)
                .setAutoCancel(true)
                .setCategory(NotificationCompat.CATEGORY_STATUS)
                // Names and reasons are nobody's business while the phone is locked.
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setPublicVersion(
                    builder(channel, icon, cluster).setContentTitle(context.getString(R.string.notice_hidden)).build(),
                )
            detail?.let { builder.setContentText(it).setStyle(NotificationCompat.BigTextStyle().bigText(it)) }
            instant(notice.timeUtc)?.let { builder.setWhen(it.toEpochMilli()).setShowWhen(true) }
            (notice.what as? Happening.ApprovalWaiting)?.let { what ->
                val left = instant(what.expiresUtc)?.let { Duration.between(Instant.now(), it).toMillis() }
                // Nobody can answer it any more.
                if (left != null && left <= 0) return@forEach
                left?.let(builder::setTimeoutAfter)
            }
            post("$cluster/${subject(notice)}", NOTICE, builder.build())
        }
    }

    /** Someone has to log in before the phone can hear anything again. */
    fun lost(cluster: String) {
        prepare()
        val text = context.getString(R.string.notices_lost_hint)
        val notification = builder(Channel.WARNING, R.drawable.ic_bell, cluster)
            .setContentTitle(context.getString(R.string.notices_lost))
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setSubText(cluster)
            .setAutoCancel(true)
            .build()
        post("$cluster/lost", NOTICE, notification)
    }

    /** Android shows this for as long as the service runs. */
    fun listening(clusters: List<String>): Notification {
        prepare()
        return builder(Channel.SERVICE, R.drawable.ic_server, clusters.firstOrNull())
            .setContentTitle(context.getString(R.string.notices_listening))
            .setContentText(clusters.joinToString())
            .setOngoing(true)
            .setShowWhen(false)
            .setSilent(true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_DEFERRED)
            .build()
    }

    private fun measured(metric: Metric, value: Float): String =
        if (metric == Metric.TEMPERATURE) "%.0f \u00B0C".format(value) else formatPercent(value, context.resources.configuration.locales[0])

    private fun name(metric: Metric) = context.getString(
        when (metric) {
            Metric.CPU -> R.string.metric_cpu
            Metric.STORAGE -> R.string.metric_storage
            Metric.TEMPERATURE -> R.string.metric_temperature
        },
    )

    private fun charge(percent: UByte?) = percent?.let {
        context.getString(R.string.notice_charge, formatPercent(it.toFloat(), context.resources.configuration.locales[0]))
    }

    /** What has happened, and more about it if there is anything. */
    private fun describe(what: Happening): Pair<String, String?> = when (what) {
        is Happening.Alert -> context.getString(R.string.notice_alert, what.host, name(what.metric), measured(what.metric, what.value)) to
            context.getString(R.string.notice_limit, measured(what.metric, what.limit))
        is Happening.AlertOver -> context.getString(R.string.notice_alert_over, what.host, name(what.metric)) to measured(what.metric, what.value)
        is Happening.HostLost -> context.getString(R.string.notice_host_lost, what.host) to null
        is Happening.HostBack -> context.getString(R.string.notice_host_back, what.host) to null
        is Happening.DiskFailing -> context.getString(R.string.notice_disk_failing, what.host) to "${what.device} (${what.model})"
        is Happening.StorageLost -> context.getString(R.string.notice_storage_lost, what.host, what.pool) to null
        is Happening.StorageBack -> context.getString(R.string.notice_storage_back, what.host, what.pool) to null
        is Happening.StorageFilling -> context.resources.getQuantityString(R.plurals.notice_storage_filling, what.days.toInt(), what.host, what.pool, what.days.toInt()) to null
        is Happening.WorkloadDown -> context.getString(R.string.notice_workload_down, what.name) to null
        is Happening.AppUpdate -> context.getString(R.string.notice_app_update, what.name) to null
        is Happening.UpdateUndone -> context.getString(R.string.notice_update_undone, what.name) to what.reason
        is Happening.BackupFailed -> context.getString(R.string.notice_backup_failed, what.name) to what.reason
        is Happening.CopyFailed -> context.getString(R.string.notice_copy_failed, what.name) to what.reason
        is Happening.TestFailed -> context.getString(R.string.notice_test_failed, what.name) to what.reason
        is Happening.ApprovalWaiting -> context.getString(R.string.notice_approval, what.requestedBy) to
            "${context.resources.askedAction(what.action)}: ${what.target}"
        is Happening.PowerLost -> context.getString(R.string.notice_power_lost, what.host) to charge(what.chargePct)
        is Happening.PowerBack -> context.getString(R.string.notice_power_back, what.host) to null
        is Happening.PoweringOff -> context.getString(R.string.notice_powering_off, what.host) to charge(what.chargePct)
        is Happening.UpdateAvailable -> context.getString(R.string.update_available, what.version) to null
        is Happening.Attention -> context.getString(R.string.notice_attention) to what.problem
    }

    companion object {
        const val SERVICE = 1
        private const val NOTICE = 2
    }
}
