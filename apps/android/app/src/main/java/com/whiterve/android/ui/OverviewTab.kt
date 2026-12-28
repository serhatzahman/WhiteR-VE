package com.whiterve.android.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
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
import androidx.compose.foundation.shape.CircleShape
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
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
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

/** So few are found without a search. */
private const val FEW = 6

@Composable
fun OverviewTab(model: AppModel, session: Session) {
    var search by rememberSaveable { mutableStateOf("") }
    var kind by rememberSaveable { mutableStateOf<Kind?>(null) }
    var tag by rememberSaveable { mutableStateOf<String?>(null) }
    var limit by rememberSaveable { mutableIntStateOf(MANY) }
    val hosts = session.hosts
    Refreshed(session, Topic.OVERVIEW) {
        item(key = "head") {
            val locale = LocalConfiguration.current.locales[0]
            val watts = hosts.mapNotNull { it.watts }.takeIf { it.isNotEmpty() }?.sum()
            val about = listOfNotNull(session.state.value?.name ?: session.saved.name, watts?.let { "%.0f W".format(locale, it) })
            PageHead(stringResource(R.string.tab_overview), about.joinToString(" \u00B7 "))
        }
        if (session.shown.size > FEW || search.isNotEmpty()) item(key = "search") { Search(search) { search = it } }
        // Whoever looks for something does not want to scroll to it.
        if (search.isBlank()) {
            val approvals = session.approvals.value.orEmpty()
            items(approvals.size, key = { approvals[it].id }) { ApprovalCard(model, session, approvals[it]) }
            val problems = session.state.value?.problems.orEmpty()
            if (problems.isNotEmpty()) item(key = "problems") { ProblemsCard(problems) }
            item(key = "summary") { Summary(session) }
        }
        item(key = "workloads") { WorkloadsCard(model, session, search, kind, { kind = it }, tag, { tag = it }, limit) { limit += MORE } }
        if (search.isBlank()) {
            if (hosts.isNotEmpty()) item(key = "hosts") { HostsCard(session, hosts) }
            item(key = "pools") { PoolsCard(session) }
            if (session.isAdmin) {
                item(key = "past") {
                    PastCard(session, stringResource(R.string.past), PastMetric.entries, "hosts") { session.cluster.hostsPast(it) }
                }
            }
        }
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
        Remark(stringResource(R.string.approval_waits), WhiteR.colors.warn)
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
    Remark(stringResource(R.string.problems), WhiteR.colors.warn)
    problems.forEach { Text(it, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.bodyMedium) }
}

/** The whole cluster in four numbers. */
@Composable
private fun Summary(session: Session) = Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
    val colors = WhiteR.colors
    Trouble(session.state.problem ?: session.workloads.problem)
    val hosts = session.hosts.filter { it.online }
    val row = Modifier.height(IntrinsicSize.Min)
    Row(row, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        val own = session.shown.filter { !it.isTemplate }
        val counts = own.groupingBy { it.status }.eachCount()
        val others = counts.filterKeys { it != Status.RUNNING }.map { (status, count) -> "${name(status)}: $count" }
        val running = (counts[Status.RUNNING] ?: 0).toString()
        Figure(
            stringResource(R.string.running_workloads),
            running.takeIf { session.workloads.value != null },
            (listOf("/ ${own.size}") + others).joinToString(" \u00B7 "),
        ) {
            // What needs someone comes before what is only stopped.
            val parts = own.sortedBy { if (it.status == Status.STOPPED) Status.entries.size else it.status.ordinal }.map {
                (if (it.status == Status.STOPPED) colors.track else color(it.status, colors)) to 1f
            }
            Parts(if (parts.size > MOST_PARTS) parts.groupBy({ it.first }, { it.second }).map { it.key to it.value.sum() } else parts)
        }
        val cpu = hosts.takeIf { it.isNotEmpty() }?.map { it.cpuPct }?.average()?.toFloat()
        val about = stringResource(R.string.hosts_count, hosts.size)
        Figure(stringResource(R.string.kpi_cpu), cpu?.let { formatPercent(it) }, about) { Spark(session.cpuHistory, colors.cpu) }
    }
    Row(row, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        val used = hosts.sumOf { it.memoryUsed.toLong() }
        val total = hosts.sumOf { it.memoryTotal.toLong() }
        Figure(stringResource(R.string.memory), percentOf(used, total), "${formatBytes(used)} / ${formatBytes(total)}") {
            Spark(session.memoryHistory, colors.memory)
        }
        val pools = session.pools.value.orEmpty().filter { it.online && it.total > 0uL }
        val size = pools.sumOf { it.total.toLong() }
        val taken = size - pools.sumOf { it.free.toLong() }
        Figure(stringResource(R.string.kpi_storage), percentOf(taken, size), "${formatBytes(taken)} / ${formatBytes(size)}") {
            Row(Modifier.padding(start = 14.dp, end = 14.dp, bottom = 16.dp), Arrangement.spacedBy(3.dp)) {
                pools.forEach { pool -> Meter(1 - pool.free.toFloat() / pool.total.toFloat(), Modifier.weight(pool.total.toFloat() / size)) }
            }
        }
    }
}

private const val MOST_PARTS = 16

@Composable
private fun percentOf(used: Long, total: Long) = if (total > 0) formatPercent(used * 100f / total) else null

@Composable
private fun RowScope.Figure(name: String, value: String?, about: String, content: @Composable () -> Unit) {
    val shape = MaterialTheme.shapes.medium
    Column(
        Modifier
            .weight(1f)
            .fillMaxHeight()
            .clip(shape)
            .background(WhiteR.colors.surface)
            .border(1.dp, WhiteR.colors.border, shape),
    ) {
        Muted(name, Modifier.padding(start = 14.dp, end = 14.dp, top = 12.dp), lines = 1)
        // One text, so that the card knows how high it is when the words take a second line. A line
        // breaks only between two facts.
        val small = MaterialTheme.typography.bodySmall
        val words = about.replace(' ', '\u00A0').replace("\u00A0\u00B7\u00A0", "\u00A0\u00B7 ")
        Text(
            buildAnnotatedString {
                append(value ?: "\u2013")
                if (value != null) withStyle(SpanStyle(WhiteR.colors.muted, small.fontSize, FontWeight.Normal, letterSpacing = 0.sp)) { append("  $words") }
            },
            Modifier.padding(horizontal = 14.dp),
            style = MaterialTheme.typography.headlineSmall.copy(fontSize = 24.sp, lineHeight = TextUnit.Unspecified, fontFeatureSettings = "tnum"),
        )
        Spacer(Modifier.weight(1f).heightIn(min = 14.dp))
        content()
    }
}

@Composable
private fun Parts(parts: List<Pair<Color, Float>>) = Row(
    Modifier.padding(start = 14.dp, end = 14.dp, bottom = 16.dp).clearAndSetSemantics {},
    Arrangement.spacedBy(3.dp),
) {
    parts.forEach { (color, share) -> Spacer(Modifier.weight(share).height(5.dp).background(color, CircleShape)) }
}

/** How a number was a moment ago. The number itself is above it. */
@Composable
private fun Spark(values: List<Float>, color: Color) = Canvas(Modifier.fillMaxWidth().height(44.dp)) {
    if (values.size < 2) return@Canvas
    val highest = values.max()
    val lowest = values.min()
    // Small changes stay small, because the line covers at least a tenth of the values.
    val span = maxOf(highest - lowest, highest * 0.1f, 1f)
    val middle = (highest + lowest) / 2
    val line = Path()
    values.forEachIndexed { index, value ->
        val x = size.width * index / (values.size - 1)
        val y = size.height * (0.45f - (value - middle) / span * 0.6f)
        if (index == 0) line.moveTo(x, y) else line.lineTo(x, y)
    }
    val area = Path().apply {
        addPath(line)
        lineTo(size.width, size.height)
        lineTo(0f, size.height)
        close()
    }
    drawPath(area, color.copy(alpha = 0.14f))
    drawPath(line, color, style = Stroke(2.dp.toPx(), join = StrokeJoin.Round))
}

@Composable
private fun HostsCard(session: Session, hosts: List<Host>) = Card(title = stringResource(R.string.hosts)) {
    hosts.forEachIndexed { index, host ->
        if (index > 0) Line(Modifier.padding(vertical = 14.dp))
        HostEntry(session, host)
    }
}

@Composable
private fun HostEntry(session: Session, host: Host) {
    val locale = LocalConfiguration.current.locales[0]
    val own = session.workloads.value.orEmpty().filter { it.host == host.name && !it.isTemplate }
    val (text, color) = condition(host)
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Column(Modifier.weight(1f)) {
            Text(host.name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            val running = stringResource(R.string.running_of, own.count { it.isRunning }, own.size)
            Muted(listOfNotNull(running, host.watts?.let { "%.0f W".format(locale, it) }).joinToString(" \u00B7 "))
        }
        Condition(text, color)
    }
    if (!host.online) return
    Row(Modifier.padding(top = 10.dp), horizontalArrangement = Arrangement.spacedBy(20.dp)) {
        Measure(stringResource(R.string.kpi_cpu), formatPercent(host.cpuPct), host.cpuPct / 100, Modifier.weight(1f))
        Measure(stringResource(R.string.memory), formatPercent(host.memoryShare * 100), host.memoryShare, Modifier.weight(1f))
    }
    val health = host.healthPct.toFloat()
    if (health < 80) {
        Muted("${stringResource(R.string.disk_health)}: ${formatPercent(health)}", Modifier.padding(top = 8.dp), WhiteR.colors.warn)
    }
}

@Composable
private fun WorkloadsCard(
    model: AppModel,
    session: Session,
    search: String,
    kind: Kind?,
    onKind: (Kind?) -> Unit,
    tag: String?,
    onTag: (String?) -> Unit,
    limit: Int,
    onMore: () -> Unit,
) = Card(padding = PaddingValues(0.dp)) {
    val all = session.shown
    val text = search.trim()
    val tags = all.flatMap { it.tags }.distinct().sorted()
    // Nobody can choose another one if the last workload with it has lost it.
    val chosenTag = tag?.takeIf { it in tags }
    val shown = all.filter { one ->
        (kind == null || one.kind == kind) &&
            (chosenTag == null || chosenTag in one.tags) &&
            (listOf(one.label, one.project, one.host) + one.tags + session.addressesOf(one)).any { it.contains(text, ignoreCase = true) }
    }
    Column(Modifier.padding(16.dp), Arrangement.spacedBy(12.dp)) {
        CardTitle(stringResource(R.string.workloads)) {
            Muted(if (shown.size == all.size) all.size.toString() else "${shown.size} / ${all.size}")
            if (chosenTag != null) TogetherMenu(model, session, chosenTag, shown)
        }
        Trouble(session.workloads.problem)
        val kinds = Kind.entries.filter { one -> all.any { it.kind == one } }
        if (kinds.size > 1) {
            val options = listOf<Pair<Kind?, String>>(null to stringResource(R.string.filter_all)) + kinds.map { it to it.short }
            Segments(options, kind, onChoose = onKind)
        }
        if (tags.isNotEmpty()) TagFilter(tags, chosenTag, onTag)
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
    Column(Modifier.weight(1f)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(9.dp)) {
            Dot(if (workload.isTemplate) colors.muted else color(workload.status, colors), Modifier.size(7.dp))
            Text(workload.name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        Muted((listOf(workload.vmid, workload.kind.short, workload.project) + workload.tags).joinToString(" \u00B7 "), lines = 1)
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
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Measure(pool.name, "${formatBytes(used)} / ${formatBytes(pool.total.toLong())}", share)
            Trend(pool)
        }
    } else {
        Row {
            Text(pool.name, Modifier.weight(1f), WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium)
            Condition(stringResource(R.string.host_offline), WhiteR.colors.err)
        }
    }
}

/** From here on people get a notice. */
private const val SOON = 14u

/** When it will be full if it goes on like this. */
@Composable
private fun Trend(pool: Pool) {
    val trend = pool.trend ?: return
    val days = trend.fullInDays
    val text = when {
        days == 0u -> stringResource(R.string.forecast_today)
        days != null -> pluralStringResource(R.plurals.forecast_full, days.toInt(), days.toInt())
        // Less than that is only noise.
        trend.bytesPerDay > pool.total.toLong() / 100_000 -> stringResource(R.string.forecast_growing, formatBytes(trend.bytesPerDay))
        else -> return
    }
    Muted(text, color = if (days != null && days <= SOON) WhiteR.colors.warn else WhiteR.colors.muted)
}
