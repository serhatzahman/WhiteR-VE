package com.whiterve.android.ui

import androidx.annotation.StringRes
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.CheckFinding
import com.whiterve.android.bridge.DiskPool
import com.whiterve.android.bridge.Exposed
import com.whiterve.android.bridge.PoolCheck
import com.whiterve.android.bridge.PoolMember
import com.whiterve.android.bridge.Severity
import com.whiterve.android.bridge.Shield
import com.whiterve.android.bridge.Upkeep
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

/** How long a workload waits in the recycle bin if it is deleted here. */
const val BIN_DAYS = 7

private const val MOST_EXPOSED = 8

/** What a finding of the checkup is about, and what to do about it. The server may know more than this app. */
fun findingTexts(name: String): Pair<Int, Int>? = when (name) {
    "pool_state" -> R.string.checkup_pool_state to R.string.checkup_pool_state_advice
    "pool_redundancy" -> R.string.checkup_pool_redundancy to R.string.checkup_pool_redundancy_advice
    "pool_monthly_check" -> R.string.checkup_pool_monthly_check to R.string.checkup_pool_monthly_check_advice
    "pool_checked" -> R.string.checkup_pool_checked to R.string.checkup_pool_checked_advice
    "disk_health" -> R.string.checkup_disk_health to R.string.checkup_disk_health_advice
    "disk_temperature" -> R.string.checkup_disk_temperature to R.string.checkup_disk_temperature_advice
    "first_password" -> R.string.checkup_first_password to R.string.checkup_first_password_advice
    "second_factor" -> R.string.checkup_second_factor to R.string.checkup_second_factor_advice
    "backup_plan" -> R.string.checkup_backup_plan to R.string.checkup_backup_plan_advice
    "backup_coverage" -> R.string.checkup_backup_coverage to R.string.checkup_backup_coverage_advice
    "backup_elsewhere" -> R.string.checkup_backup_elsewhere to R.string.checkup_backup_elsewhere_advice
    "backup_recent" -> R.string.checkup_backup_recent to R.string.checkup_backup_recent_advice
    "mail" -> R.string.checkup_mail to R.string.checkup_mail_advice
    "storage_online" -> R.string.checkup_storage_online to R.string.checkup_storage_online_advice
    "storage_space" -> R.string.checkup_storage_space to R.string.checkup_storage_space_advice
    "system_updates" -> R.string.checkup_system_updates to R.string.checkup_system_updates_advice
    "update" -> R.string.checkup_update to R.string.checkup_update_advice
    "ups" -> R.string.checkup_ups to R.string.checkup_ups_advice
    "virtualization" -> R.string.checkup_virtualization to R.string.checkup_virtualization_advice
    "web_access" -> R.string.checkup_web_access to R.string.checkup_web_access_advice
    else -> null
}

/** The sentence that says what a measured value counts. Without one, the value says enough. */
@StringRes
fun findingUnit(name: String): Int? = when (name) {
    "pool_checked" -> R.string.checkup_value_days
    "disk_health" -> R.string.checkup_value_points
    "backup_coverage", "backup_elsewhere", "backup_recent" -> R.string.checkup_value_workloads
    "storage_space" -> R.string.checkup_value_full
    "system_updates" -> R.string.checkup_value_updates
    else -> null
}

/** What the backups of a workload lack. */
@StringRes
fun gapText(gap: String): Int? = when (gap) {
    "no_backup" -> R.string.gap_no_backup
    "stale" -> R.string.gap_stale
    "last_failed" -> R.string.gap_last_failed
    "same_host" -> R.string.gap_same_host
    "single_copy" -> R.string.gap_single_copy
    "no_offsite" -> R.string.gap_no_offsite
    "not_locked" -> R.string.gap_not_locked
    "not_tested" -> R.string.gap_not_tested
    else -> null
}

/** A score out of 100 is good from 80 and poor below 50. */
@Composable
private fun scoreColor(score: Int): Color = when {
    score >= 80 -> WhiteR.colors.ok
    score >= 50 -> WhiteR.colors.warn
    else -> WhiteR.colors.err
}

/** Whether the host is set up well and in good health, and what is not. */
@Composable
fun CheckupCard(session: Session) {
    val check = session.check.value
    Card(
        title = stringResource(R.string.checkup),
        right = { check?.let { Number(stringResource(R.string.checkup_points, it.score.toInt())) } },
    ) {
        Trouble(session.check.problem)
        if (check == null) {
            if (session.check.problem == null) Muted(stringResource(R.string.loading))
            return@Card
        }
        Meter(check.score.toInt() / 100f, color = scoreColor(check.score.toInt()))
        Muted(stringResource(R.string.checkup_setup, check.setupDone.toString(), check.setupTotal.toString()), Modifier.padding(top = 8.dp))
        if (check.findings.isEmpty()) Muted(stringResource(R.string.checkup_well))
        check.findings.forEach { finding ->
            Line(Modifier.padding(top = 6.dp))
            FindingEntry(finding)
        }
    }
}

@Composable
private fun FindingEntry(finding: CheckFinding) {
    val texts = findingTexts(finding.name)
    val about = texts?.let { stringResource(it.first) } ?: finding.name
    val unit = findingUnit(finding.name)
    val measured = finding.value?.let { value ->
        when {
            unit != null -> stringResource(unit, value)
            finding.name == "disk_temperature" -> "$value \u00B0C"
            else -> value
        }
    }
    val advice = texts?.let { stringResource(it.second) }
    val color = when (finding.severity) {
        Severity.FAILURE -> WhiteR.colors.err
        Severity.WARNING -> WhiteR.colors.warn
        Severity.HINT -> WhiteR.colors.muted
    }
    Entry(
        finding.subject?.let { "$about: $it" } ?: about,
        detail = listOfNotNull(measured, advice).joinToString(". ").ifEmpty { null },
        left = { Dot(color) },
    )
}

/** The pools of the host that someone looks at, and the disks they are made of. */
@Composable
fun PoolDisksCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.pool_disks)) {
    Trouble(session.diskPools.problem)
    val pools = session.diskPools.value
    if (pools == null) {
        if (session.diskPools.problem == null) Muted(stringResource(R.string.loading))
        return@Card
    }
    if (pools.isEmpty()) Muted(stringResource(R.string.pool_disks_empty))
    pools.forEachIndexed { index, pool ->
        if (index > 0) Line(Modifier.padding(vertical = 6.dp))
        PoolPart(model, session, pool)
    }
    if (pools.isNotEmpty()) Muted(stringResource(R.string.pool_more), Modifier.padding(top = 8.dp))
}

@Composable
private fun PoolPart(model: AppModel, session: Session, pool: DiskPool) {
    val check = pool.check
    val isChecking = check?.isRunning == true
    val topics = setOf(Topic.DISK_POOLS, Topic.CHECKUP)
    val color = when {
        !pool.isWell -> WhiteR.colors.err
        !pool.isSafe -> WhiteR.colors.warn
        else -> WhiteR.colors.ok
    }
    val facts = listOfNotNull(
        stringResource(R.string.pool_used, formatBytes(pool.used.toLong()), formatBytes(pool.size.toLong())),
        stringResource(if (pool.isSafe) R.string.pool_safe else R.string.pool_single),
        if (pool.isSystem) stringResource(R.string.pool_system) else null,
    )
    Entry(pool.name, detail = "${facts.joinToString()}\n${describe(check)}", left = { Dot(color) }) {
        Condition(pool.state, color)
        // Copying to a new disk cannot be stopped.
        if (check?.isRunning != true || !check.isRebuild) {
            val title = stringResource(R.string.job_pool_check, pool.name)
            val about = stringResource(if (isChecking) R.string.pool_check_stop else R.string.pool_check_now)
            Tool(if (isChecking) R.drawable.ic_x else R.drawable.ic_search, "$about: ${pool.name}") {
                model.run(session, title, Action.Upkeep(Upkeep.CheckPool(session.host, pool.name, isChecking)), topics)
            }
        }
    }
    val monthly = stringResource(R.string.job_pool_monthly, pool.name)
    Toggle(stringResource(R.string.pool_monthly), pool.monthlyCheck) {
        model.run(session, monthly, Action.Upkeep(Upkeep.CheckPoolMonthly(session.host, pool.name, it)), topics)
    }
    pool.disks.forEach { MemberEntry(it) }
}

@Composable
private fun describe(check: PoolCheck?): String {
    val finished = check?.finished
    val kind = stringResource(if (check?.isRebuild == true) R.string.pool_scan_copy else R.string.pool_scan_check)
    val errors = check?.errors?.toLong() ?: 0
    return when {
        check == null -> stringResource(R.string.pool_scan_never)
        check.isRunning -> stringResource(R.string.pool_scan_running, kind, formatPercent(check.percent ?: 0f))
        finished == null -> stringResource(R.string.pool_scan_never)
        errors > 0 -> stringResource(R.string.pool_scan_errors, kind, formatTime(finished * 1000), errors.toString())
        else -> stringResource(R.string.pool_scan_done, kind, formatTime(finished * 1000))
    }
}

@Composable
private fun MemberEntry(disk: PoolMember) {
    val isMissing = disk.model.isEmpty()
    val about = when {
        isMissing -> stringResource(R.string.pool_disk_missing)
        else -> "${disk.model}, ${formatBytes(disk.size.toLong())}"
    }
    val errors = if (disk.errors > 0uL) stringResource(R.string.pool_disk_errors, disk.errors.toLong()) else null
    Entry(disk.device, detail = listOfNotNull(about, errors).joinToString(". ")) {
        val text = if (disk.isWell) stringResource(R.string.pool_disk_well) else disk.state
        Condition(text, if (disk.isWell) WhiteR.colors.ok else WhiteR.colors.err)
    }
}

/** Workloads that were deleted not long ago and can still come back. */
@Composable
fun BinCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.bin)) {
    var asked by rememberSaveable { mutableStateOf<Int?>(null) }
    val confirm = rememberConfirmation()
    val topics = Topic.OVERVIEW + Topic.DELETED
    Trouble(session.deleted.problem)
    Muted(stringResource(R.string.bin_note), Modifier.padding(bottom = 6.dp))
    val deleted = session.deleted.value.orEmpty().filter { session.project == null || it.project == session.project }
    deleted.forEachIndexed { index, one ->
        if (index > 0) Line()
        val restore = stringResource(R.string.bin_restore_of, one.name)
        val remove = stringResource(R.string.bin_remove)
        Entry("${one.vmid} ${one.name}", detail = stringResource(R.string.bin_about, one.deletedBy, formatTime(one.purgeUtc))) {
            if (session.canOperate) {
                Tool(R.drawable.ic_rotate_ccw, restore) {
                    model.run(session, restore, Action.Upkeep(Upkeep.RestoreDeleted(one.vmid)), topics)
                }
                Tool(R.drawable.ic_trash_2, "$remove: ${one.name}", color = WhiteR.colors.err) { asked = one.vmid.toInt() }
            }
        }
    }
    deleted.find { it.vmid.toInt() == asked }?.let { one ->
        val title = stringResource(R.string.job_delete, one.name)
        Question(title, stringResource(R.string.bin_remove), { asked = null }, isDangerous = true, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.Purge(one.vmid), topics)
                asked = null
            }
        }) { Text(stringResource(R.string.bin_remove_note), style = MaterialTheme.typography.bodyMedium) }
    }
}

/** How well the backups protect the workloads, by the rule of three copies, two places, one of them far away. */
@Composable
fun ShieldCard(session: Session) {
    val shield = session.shield.value
    Card(
        title = stringResource(R.string.shield),
        right = { shield?.let { Number(stringResource(R.string.shield_score, it.score.toInt())) } },
    ) {
        Trouble(session.shield.problem)
        if (shield == null) {
            if (session.shield.problem == null) Muted(stringResource(R.string.loading))
            return@Card
        }
        Meter(shield.score.toInt() / 100f, color = scoreColor(shield.score.toInt()))
        val counts = stringResource(R.string.shield_counts, shield.good.toInt(), shield.fair.toInt(), shield.weak.toInt(), shield.missing.toInt())
        Muted(counts, Modifier.padding(top = 8.dp))
        val exposed = shield.exposed.filter { session.project == null || it.project == session.project }
        exposed.take(MOST_EXPOSED).forEach { workload ->
            Line(Modifier.padding(top = 6.dp))
            ExposedEntry(workload)
        }
        Muted(stringResource(R.string.shield_note), Modifier.padding(top = 8.dp))
    }
}

@Composable
private fun ExposedEntry(workload: Exposed) {
    val (text, color) = when (workload.shield) {
        Shield.MISSING -> R.string.shield_missing to WhiteR.colors.err
        Shield.WEAK -> R.string.shield_weak to WhiteR.colors.warn
        Shield.FAIR, Shield.GOOD -> R.string.shield_fair to WhiteR.colors.muted
    }
    val gaps = workload.gaps.mapNotNull { gapText(it) }.map { stringResource(it) }
    Entry("${workload.vmid} ${workload.name}", detail = gaps.joinToString(". ").ifEmpty { null }) {
        Condition(stringResource(text), color)
    }
}
