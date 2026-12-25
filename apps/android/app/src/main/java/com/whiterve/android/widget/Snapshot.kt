package com.whiterve.android.widget

import android.content.Context
import androidx.core.content.edit
import com.whiterve.android.bridge.Summary
import org.json.JSONException
import org.json.JSONObject

/** The few numbers on the home screen, and when they were true. */
data class Snapshot(
    val cluster: String,
    val running: Int,
    val total: Int,
    val isolated: Int,
    val openApprovals: Int,
    val cpuPct: Float?,
    val memoryPct: Float?,
    val millis: Long,
) {
    fun toJson(): String = JSONObject()
        .put("cluster", cluster)
        .put("running", running)
        .put("total", total)
        .put("isolated", isolated)
        .put("approvals", openApprovals)
        .put("cpu", cpuPct?.toDouble())
        .put("memory", memoryPct?.toDouble())
        .put("millis", millis)
        .toString()

    companion object {
        fun of(cluster: String, summary: Summary, millis: Long) = Snapshot(
            cluster = cluster,
            running = summary.running.toInt(),
            total = summary.total.toInt(),
            isolated = summary.isolated.toInt(),
            openApprovals = summary.openApprovals.toInt(),
            cpuPct = summary.cpuPct,
            memoryPct = summary.memoryPct,
            millis = millis,
        )

        fun fromJson(text: String): Snapshot? = try {
            val json = JSONObject(text)
            fun percent(name: String) = json.optDouble(name).toFloat().takeIf { !it.isNaN() }
            Snapshot(
                cluster = json.getString("cluster"),
                running = json.getInt("running"),
                total = json.getInt("total"),
                isolated = json.getInt("isolated"),
                openApprovals = json.getInt("approvals"),
                cpuPct = percent("cpu"),
                memoryPct = percent("memory"),
                millis = json.getLong("millis"),
            )
        } catch (_: JSONException) {
            null
        }
    }
}

class SnapshotStore(context: Context) {
    private val file = context.getSharedPreferences("widget", Context.MODE_PRIVATE)

    fun load(): Snapshot? = file.getString(KEY, null)?.let(Snapshot::fromJson)

    fun save(snapshot: Snapshot) = file.edit { putString(KEY, snapshot.toJson()) }

    fun clear() = file.edit { remove(KEY) }

    private companion object {
        const val KEY = "snapshot"
    }
}
