package com.whiterve.android.ui

import android.content.res.Resources
import androidx.annotation.StringRes
import com.whiterve.android.R

@StringRes
private fun label(action: String): Int? = when (action) {
    "workload.delete" -> R.string.asks_workload_delete
    "workload.stop" -> R.string.asks_workload_stop
    "workload.isolate" -> R.string.asks_workload_isolate
    "workload.exec" -> R.string.asks_workload_exec
    "workload.detach" -> R.string.asks_workload_detach
    "workload.restore_snapshot" -> R.string.asks_workload_restore
    "workload.delete_snapshot" -> R.string.asks_snapshot_delete
    "vapp.stop" -> R.string.asks_vapp_stop
    "schedule.create" -> R.string.asks_schedule_create
    "node.power_off" -> R.string.asks_node_power_off
    "node.remove" -> R.string.asks_node_remove
    "node.confirm_down" -> R.string.asks_node_confirm_down
    "replica.delete" -> R.string.asks_replica_delete
    "backup.delete" -> R.string.asks_backup_delete
    "backup.forget_repository" -> R.string.asks_backup_forget
    else -> null
}

/** What someone else has to approve. Newer servers may ask for more. */
fun Resources.askedAction(action: String): String = label(action)?.let(::getString) ?: action
