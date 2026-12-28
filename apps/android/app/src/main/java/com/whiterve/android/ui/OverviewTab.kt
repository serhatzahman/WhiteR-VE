package com.whiterve.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.Page
import com.whiterve.android.R
import com.whiterve.android.bridge.Approval
import com.whiterve.android.bridge.Host
import com.whiterve.android.bridge.Kind
import com.whiterve.android.bridge.Pool
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR

/** More workloads than this are only shown when someone asks for them. */
private const val MANY = 12
private const val MORE = 40

@Composable
fun OverviewTab(model: AppModel, session: Session) {
    var search by rememberSaveable { mutableStateOf("") }
    var kind by rememberSaveable { mutableStateOf<Kind?>(null) }
    var limit by rememberSaveable { mutableIntStateOf(MANY) }
    Refreshed(session, Topic.OVERVIEW) {
        item(key = "head") {
            val locale = LocalConfiguration.current.locales[0]
            val hosts = session.hosts
            val watts = hosts.mapNotNull { it.watts }.takeIf { it.isNotEmpty() }?.sum()
            val about = listOfNotNull("${stringResource(R.string.host)}: ${hosts.size}", watts?.let { "%.0f W".format(locale, it) })
            PageHead(session.state.value?.name ?: session.saved.name, about.joinToString(" · "))
        }
        val approvals = session.approvals.value.orEmpty()
        items(approvals.size, key = { approvals[it].id }) { ApprovalCard(model, session, approvals[it]) }
        val problems = session.state.value?.problems.orEmpty()
        if (problems.isNotEmpty()) item(key = "problems") { ProblemsCard(problems) }
        item(key = "summary") { Summary(session) }
        val hosts = session.hosts
        items(hosts.size, key = { "host ${hosts[it].name}" }) { HostCard(session, hosts[it]) }
        item(key = "workloads") {
            WorkloadsCard(model, session, search, { search = it }, kind, { kind = it }, limit) { limit += MORE }
        }
        if (session.isAdmin) {
            item(key = "past") {
                PastCard(session, stringResource(R.string.past), PastMetric.entries, "hosts") { session.cluster.hostsPast(it) }
            }
        }
        item(key = "pools") { PoolsCard(session) }
    }
}

/** Something that another person or a language model wants to do, and is not allowed to alone. */
@Composable
fun ApprovalCard(model: AppModel, session: Session, approval: Approval) {
    val confirm = rememberConfirmation()
    var problem by remember { mutableStateOf<String?>(null) }
    Card(border = WhiteR.colors.warn) {
        val action = LocalResources.current.askedAction(approval.action)
        val target = session.workloads.value.orEmpty().find { it.id in approval.target }?.label ?: approval.target
        Condition(stringResource(R.string.approval_waits), WhiteR.colors.warn)
        Text(action, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.titleMedium)
        Text(target, style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
        Muted(stringResource(R.string.approval_by, approval.requestedBy, approval.project), Modifier.padding(top = 2.dp))
        Trouble(problem)
        Row(Modifier.padding(top = 12.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Secondary(stringResource(R.string.deny), Modifier.weight(1f)) {
                model.answer(session, approval.id, false) { problem = it }
            }
            Primary(stringResource(R.string.approve), Modifier.weight(1f)) {
                confirm("$action: $target") { model.answer(session, approval.id, true) { problem = it } }
            }
        }
    }
}

@Composable
fun ProblemsCard(problems: List<String>) = Card(border = WhiteR.colors.warn) {
    Condition(stringResource(R.string.problems), WhiteR.colors.warn)
    problems.forEach { Text(it, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.bodyMedium) }
}

/** The whole cluster in four numbers. */
@Composable
private fun Summary(session: Session) = Card(padding = PaddingValues(0.dp)) {
    val problem = session.state.problem ?: session.workloads.problem
    if (problem != null) Box(Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) { Trouble(problem) }
    val own = session.shown.filter { !it.isTemplate }
    val isKnown = session.workloads.value != null
    val running = own.count { it.isRunning }
    val others = own.filter { it.status != Status.RUNNING }.groupingBy { it.status }.eachCount()
    val hosts = session.hosts.filter { it.online }
    val cpu = hosts.takeIf { it.isNotEmpty() }?.map { it.cpuPct }?.average()?.toFloat()
    Row(Modifier.height(IntrinsicSize.Min)) {
        Cell(
            R.drawable.ic_boxes,
            stringResource(R.string.workloads),
            running.toString().takeIf { isKnown },
            own.size.toString(),
            if (own.isNotEmpty()) running.toFloat() / own.size else null,
            others.entries.map { (status, count) -> "${name(status)}: $count" }.joinToString(" · "),
            WhiteR.colors.accent,
        )
        Upright()
        val peak = session.cpuHistory.maxOrNull()
        Cell(
            R.drawable.ic_cpu,
            stringResource(R.string.kpi_cpu),
            cpu?.let { formatPercent(it) },
            null,
            cpu?.let { it / 100 },
            peak?.let { "${stringResource(R.string.past_peak)} ${formatPercent(it)}" }.orEmpty(),
        )
    }
    Line()
    Row(Modifier.height(IntrinsicSize.Min)) {
        val used = hosts.sumOf { it.memoryUsed.toLong() }
        val total = hosts.sumOf { it.memoryTotal.toLong() }
        Amount(R.drawable.ic_memory_stick, stringResource(R.string.memory), used, total)
        Upright()
        val pools = session.pools.value.orEmpty().filter { it.online }
        val size = pools.sumOf { it.total.toLong() }
        Amount(R.drawable.ic_hard_drive, stringResource(R.string.kpi_storage), size - pools.sumOf { it.free.toLong() }, size)
    }
}

@Composable
private fun RowScope.Amount(icon: Int, name: String, used: Long, total: Long) = Cell(
    icon,
    name,
    formatBytes(used).takeIf { total > 0 },
    formatBytes(total),
    if (total > 0) used.toFloat() / total else null,
    if (total > 0) stringResource(R.string.kpi_free, formatBytes(total - used)) else "",
)

@Composable
private fun Upright() = Spacer(Modifier.width(1.dp).fillMaxHeight().background(WhiteR.colors.border))

@Composable
private fun RowScope.Cell(
    icon: Int,
    name: String,
    value: String?,
    most: String?,
    share: Float?,
    note: String,
    color: Color = WhiteR.colors.load(share ?: 0f),
) = Column(Modifier.weight(1f).padding(16.dp), Arrangement.spacedBy(8.dp)) {
    val colors = WhiteR.colors
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(7.dp)) {
        Picture(icon, Modifier.size(16.dp))
        Text(name, color = colors.muted, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
    }
    val large = MaterialTheme.typography.headlineSmall
    val small = MaterialTheme.typography.bodySmall.toSpanStyle()
    val text = buildAnnotatedString {
        append(value ?: "-")
        if (value != null && most != null) withStyle(small.merge(SpanStyle(colors.muted))) { append(" / $most") }
    }
    Text(text, style = large.copy(fontFeatureSettings = "tnum"))
    if (share != null) Meter(share, color = color)
    if (note.isNotEmpty()) Muted(note)
}

@Composable
private fun HostCard(session: Session, host: Host) {
    val own = session.workloads.value.orEmpty().filter { it.host == host.name && !it.isTemplate }
    val (text, color) = condition(host)
    Card {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Symbol(R.drawable.ic_server)
            Column(Modifier.weight(1f)) {
                Text(host.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Muted(stringResource(R.string.running_of, own.count { it.isRunning }, own.size))
            }
            Condition(text, color)
        }
        if (!host.online) return@Card
        Row(Modifier.padding(top = 14.dp, bottom = 8.dp)) {
            Text(stringResource(R.string.memory), Modifier.weight(1f), WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium)
            Number("${formatBytes(host.memoryUsed.toLong())} / ${formatBytes(host.memoryTotal.toLong())}")
        }
        MemoryStrip(session, host, own)
        Row(Modifier.padding(top = 14.dp), horizontalArrangement = Arrangement.spacedBy(20.dp)) {
            Measure(stringResource(R.string.kpi_cpu), formatPercent(host.cpuPct), host.cpuPct / 100, Modifier.weight(1f))
            val health = host.healthPct.toFloat()
            val isWorn = health < 80
            Measure(
                stringResource(R.string.disk_health),
                formatPercent(health),
                health / 100,
                Modifier.weight(1f),
                if (isWorn) WhiteR.colors.warn else WhiteR.colors.ok,
            )
        }
    }
}

/** Who uses the memory of a host. The list of workloads says the same in numbers. */
@Composable
private fun MemoryStrip(session: Session, host: Host, own: List<WorkloadItem>) {
    val colors = WhiteR.colors
    val total = host.memoryTotal.toFloat().coerceAtLeast(1f)
    val parts = own.mapNotNull { one -> session.memoryUsed(one)?.let { one to it } }.sortedByDescending { it.second }
    val rest = (host.memoryUsed.toLong() - parts.sumOf { it.second }).coerceAtLeast(0)
    val about = parts.joinToString { (one, used) -> "${one.name} ${formatBytes(used)}" }
    BoxWithConstraints(
        Modifier
            .fillMaxWidth()
            .height(32.dp)
            .clip(MaterialTheme.shapes.extraSmall)
            .background(colors.elevated)
            .clearAndSetSemantics { contentDescription = about },
    ) {
        val width = maxWidth
        Row {
            parts.forEach { (one, used) ->
                val own = width * (used / total)
                val isolated = colors.err.copy(alpha = 0.45f).compositeOver(colors.surface)
                Box(Modifier.width(own).padding(end = 1.dp).fillMaxHeight().background(if (one.status == Status.ISOLATED) isolated else colors.platinum)) {
                    if (own > 56.dp) {
                        Text(
                            one.name,
                            Modifier.align(Alignment.CenterStart).padding(horizontal = 7.dp),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            style = MaterialTheme.typography.labelSmall,
                        )
                    }
                }
            }
            // What the host itself uses.
            Spacer(Modifier.width(width * (rest / total)).fillMaxHeight().background(colors.border))
        }
    }
}

@Composable
private fun WorkloadsCard(
    model: AppModel,
    session: Session,
    search: String,
    onSearch: (String) -> Unit,
    kind: Kind?,
    onKind: (Kind?) -> Unit,
    limit: Int,
    onMore: () -> Unit,
) = Card(padding = PaddingValues(0.dp)) {
    val all = session.shown
    val text = search.trim()
    val shown = all.filter { one ->
        (kind == null || one.kind == kind) &&
            (listOf(one.label, one.project, one.host) + session.addressesOf(one)).any { it.contains(text, ignoreCase = true) }
    }
    Column(Modifier.padding(16.dp), Arrangement.spacedBy(12.dp)) {
        CardTitle(stringResource(R.string.workloads)) { Muted(all.size.toString()) }
        Trouble(session.workloads.problem)
        if (all.size > 6) Search(search, onSearch)
        val kinds = Kind.entries.filter { one -> all.any { it.kind == one } }
        if (kinds.size > 1) {
            val options = listOf<Pair<Kind?, String>>(null to stringResource(R.string.filter_all)) + kinds.map { it to it.short }
            Segments(options, kind, onChoose = onKind)
        }
        if (shown.isEmpty()) {
            val empty = when {
                session.workloads.value == null -> R.string.loading
                all.isEmpty() -> R.string.workloads_empty
                else -> R.string.nothing_found
            }
            Muted(stringResource(empty))
        }
    }
    // A few more are not worth another tap.
    val visible = if (shown.size > limit + 3) shown.take(limit) else shown
    visible.forEach { one ->
        Line()
        WorkloadRow(model, session, one)
    }
    if (visible.size < shown.size) {
        Line()
        Box(Modifier.fillMaxWidth().clickable(onClick = onMore).heightIn(min = 48.dp), contentAlignment = Alignment.Center) {
            Text(stringResource(R.string.map_more, shown.size - visible.size), style = MaterialTheme.typography.labelLarge)
        }
    }
}

@Composable
private fun WorkloadRow(model: AppModel, session: Session, workload: WorkloadItem) = Row(
    Modifier
        .fillMaxWidth()
        .clickable { model.page = Page.Workload(workload.vmid) }
        .heightIn(min = 64.dp)
        .padding(start = 16.dp, end = if (session.canOperate) 4.dp else 16.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(12.dp),
) {
    val colors = WhiteR.colors
    Dot(if (workload.isTemplate) colors.muted else color(workload.status, colors))
    Column(Modifier.weight(1f)) {
        Text(workload.name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Muted(listOf(workload.vmid, workload.kind.short, workload.project).joinToString(" · "), lines = 1)
    }
    Column(horizontalAlignment = Alignment.End) {
        val cpu = session.cpuShare(workload)
        val state = if (workload.isTemplate) stringResource(R.string.template) else name(workload.status)
        if (cpu != null) Number("${stringResource(R.string.kpi_cpu)} ${formatPercent(cpu * 100)}", style = MaterialTheme.typography.labelMedium)
        if (cpu != null && workload.status == Status.RUNNING) {
            Muted(formatBytes(session.memoryUsed(workload) ?: 0))
        } else {
            val isUnusual = workload.status != Status.RUNNING && workload.status != Status.STOPPED
            Muted(state, color = if (isUnusual) color(workload.status, colors) else colors.muted)
        }
    }
    WorkloadMenu(model, session, workload, isShort = false)
}

@Composable
fun PoolsCard(session: Session) = Card(title = stringResource(R.string.pools)) {
    Trouble(session.pools.problem)
    val pools = session.pools.value
    if (pools?.isEmpty() == true) Muted(stringResource(R.string.pools_empty))
    Column(verticalArrangement = Arrangement.spacedBy(14.dp)) { pools.orEmpty().forEach { PoolEntry(it) } }
}

@Composable
private fun PoolEntry(pool: Pool) {
    val used = (pool.total.toLong() - pool.free.toLong()).coerceAtLeast(0)
    val share = if (pool.total > 0uL) used.toFloat() / pool.total.toFloat() else 0f
    if (pool.online) {
        Measure(pool.name, "${formatBytes(used)} / ${formatBytes(pool.total.toLong())}", share)
    } else {
        Row {
            Text(pool.name, Modifier.weight(1f), WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium)
            Condition(stringResource(R.string.host_offline), WhiteR.colors.err)
        }
    }
}
