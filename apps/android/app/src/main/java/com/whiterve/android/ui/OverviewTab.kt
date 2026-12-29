package com.whiterve.android.ui

import androidx.annotation.DrawableRes
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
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
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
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

/** More workloads than this on one host are only shown when someone asks for them. */
private const val MANY = 12
private const val MORE = 40

/** So few are found without a search. */
private const val FEW = 6

/** From here on people get a notice about a pool that fills up. */
private const val SOON = 14u

/** What the cluster does, what waits for someone, and every host with what runs on it. */
@Composable
fun OverviewTab(model: AppModel, session: Session) {
    var search by rememberSaveable { mutableStateOf("") }
    var kind by rememberSaveable { mutableStateOf<Kind?>(null) }
    var tag by rememberSaveable { mutableStateOf<String?>(null) }
    val hosts = session.hosts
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
    val isFiltered = shown.size != all.size
    val waits = waits(model, session)
    val approvals = session.approvals.value.orEmpty()
    Refreshed(session, Topic.OVERVIEW + Topic.APP_UPDATES) {
        item(key = "head") { Verdict(session, approvals.size + waits.size) }
        // Whoever looks for something does not want to scroll to it.
        if (text.isEmpty() && (approvals.isNotEmpty() || waits.isNotEmpty())) {
            item(key = "waiting") { WaitingList(model, session, approvals, waits) }
        }
        item(key = "tools") { Tools(model, session, all, shown, search, { search = it }, kind, { kind = it }, tags, chosenTag) { tag = it } }
        val places = (hosts.map { it.name } + shown.map { it.host }).distinct()
        places.forEach { name ->
            val here = shown.filter { it.host == name }
            if (here.isNotEmpty() || !isFiltered) {
                item(key = "host $name") { HostPanel(model, session, hosts.find { it.name == name }, name, here) }
            }
        }
        if (text.isEmpty()) {
            if (hosts.isNotEmpty()) item(key = "cluster") { ClusterCard(session, hosts) }
            item(key = "pools") { PoolsCard(session) }
            if (session.isAdmin) {
                item(key = "past") {
                    PastCard(session, stringResource(R.string.past), PastMetric.entries, "hosts") { session.cluster.hostsPast(it) }
                }
            }
        }
    }
}

/** The page says what goes on in place of its name. */
@Composable
private fun Verdict(session: Session, waiting: Int) {
    val known = session.workloads.value
    if (known == null) {
        PageHead(stringResource(R.string.tab_overview), stringResource(R.string.loading).takeIf { session.workloads.problem == null })
        Trouble(session.workloads.problem)
        return
    }
    val running = session.shown.count { !it.isTemplate && it.status == Status.RUNNING }
    val about = if (waiting == 0) {
        stringResource(R.string.verdict_calm)
    } else {
        pluralStringResource(R.plurals.verdict_waiting, waiting, waiting)
    }
    Column {
        PageHead(pluralStringResource(R.plurals.verdict_running, running, running), about)
        Trouble(session.state.problem ?: session.workloads.problem)
    }
}

/** Something that needs a person, with the place where it can be dealt with. */
private class Wait(
    @param:DrawableRes val icon: Int,
    val color: Color,
    val title: String,
    val about: String?,
    val onOpen: (() -> Unit)? = null,
)

@Composable
private fun waits(model: AppModel, session: Session): List<Wait> {
    val colors = WhiteR.colors
    val all = mutableListOf<Wait>()
    session.state.value?.problems.orEmpty().forEach { all += Wait(R.drawable.ic_triangle_alert, colors.warn, it, null) }
    session.hosts.filter { !it.online && !it.standby }.forEach {
        all += Wait(R.drawable.ic_server, colors.err, stringResource(R.string.wait_host, it.name), stringResource(R.string.wait_host_about))
    }
    session.shown.forEach { one ->
        val open = { model.page = Page.Workload(one.vmid) }
        if (one.status == Status.ERROR) {
            all += Wait(one.icon, colors.err, stringResource(R.string.wait_workload_error, one.name), stringResource(R.string.wait_workload_error_about), open)
        }
        if (one.status == Status.ISOLATED) {
            val about = stringResource(R.string.wait_workload_isolated_about)
            all += Wait(R.drawable.ic_shield_alert, colors.err, stringResource(R.string.wait_workload_isolated, one.name), about, open)
        }
    }
    session.pools.value.orEmpty().forEach { pool ->
        val days = pool.trend?.fullInDays
        val used = stringResource(R.string.wait_pool_used, "${formatBytes((pool.total - pool.free).toLong())} / ${formatBytes(pool.total.toLong())}")
        when {
            !pool.online -> all += Wait(
                R.drawable.ic_hard_drive,
                colors.err,
                stringResource(R.string.wait_pool_lost, pool.name),
                stringResource(R.string.wait_pool_lost_about),
            )
            days == 0u -> all += Wait(R.drawable.ic_hard_drive, colors.warn, stringResource(R.string.wait_pool_today, pool.name), used)
            days != null && days <= SOON -> {
                val title = pluralStringResource(R.plurals.wait_pool_filling, days.toInt(), pool.name, days.toInt())
                all += Wait(R.drawable.ic_hard_drive, colors.warn, title, used)
            }
        }
    }
    session.appUpdates.value.orEmpty().forEach { update ->
        val name = session.workload(update.vmid)?.takeIf { it in session.shown }?.name ?: return@forEach
        all += Wait(
            R.drawable.ic_circle_arrow_up,
            colors.secondary,
            stringResource(R.string.notice_app_update, name),
            stringResource(R.string.wait_update_about),
        ) { model.tab = Tab.APPS }
    }
    return all
}

/** A plain list between two lines: what comes first is what needs someone most. */
@Composable
private fun WaitingList(model: AppModel, session: Session, approvals: List<Approval>, waits: List<Wait>) = Column {
    Line(color = WhiteR.colors.border)
    approvals.forEachIndexed { index, approval ->
        if (index > 0) Line()
        ApprovalEntry(model, session, approval, Modifier.padding(vertical = 14.dp))
    }
    waits.forEachIndexed { index, wait ->
        if (index > 0 || approvals.isNotEmpty()) Line()
        Row(
            Modifier
                .fillMaxWidth()
                .then(if (wait.onOpen != null) Modifier.clickable(onClick = wait.onOpen) else Modifier)
                .heightIn(min = 56.dp)
                .padding(vertical = 12.dp),
            horizontalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Symbol(wait.icon, Modifier.padding(top = 1.dp), wait.color)
            Column(Modifier.weight(1f)) {
                Text(wait.title, style = MaterialTheme.typography.titleSmall)
                wait.about?.let { Muted(it) }
            }
            if (wait.onOpen != null) Picture(R.drawable.ic_chevron_right, Modifier.align(Alignment.CenterVertically))
        }
    }
    Line(color = WhiteR.colors.border)
}

/** Something that another person or a language model wants to do, and is not allowed to alone. */
@Composable
private fun ApprovalEntry(model: AppModel, session: Session, approval: Approval, modifier: Modifier = Modifier) {
    val confirm = rememberConfirmation()
    var problem by remember { mutableStateOf<String?>(null) }
    val action = LocalResources.current.askedAction(approval.action)
    val target = session.workloads.value.orEmpty().find { it.id in approval.target }?.label ?: approval.target
    Row(modifier, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
        Symbol(R.drawable.ic_shield_alert, Modifier.padding(top = 1.dp), WhiteR.colors.warn)
        Column(Modifier.weight(1f)) {
            Text("$action: $target", style = MaterialTheme.typography.titleSmall, maxLines = 3, overflow = TextOverflow.Ellipsis)
            Muted("${stringResource(R.string.approval_waits)}, ${stringResource(R.string.approval_by, approval.requestedBy, approval.project)}")
            Trouble(problem)
            Row(Modifier.padding(top = 10.dp), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Secondary(stringResource(R.string.deny), Modifier.weight(1f)) {
                    model.answer(session, approval.id, false) { problem = it }
                }
                Primary(stringResource(R.string.approve), Modifier.weight(1f)) {
                    confirm("$action: $target") { model.answer(session, approval.id, true) { problem = it } }
                }
            }
        }
    }
}

/** The same on pages that have nothing else to say about it. */
@Composable
fun ApprovalCard(model: AppModel, session: Session, approval: Approval) = Card { ApprovalEntry(model, session, approval) }

@Composable
fun ProblemsCard(problems: List<String>) = Card {
    Remark(stringResource(R.string.problems), WhiteR.colors.warn)
    problems.forEach { Text(it, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.bodyMedium) }
}

/** What narrows the workloads down. Every kind says how many there are of it. */
@Composable
private fun Tools(
    model: AppModel,
    session: Session,
    all: List<WorkloadItem>,
    shown: List<WorkloadItem>,
    search: String,
    onSearch: (String) -> Unit,
    kind: Kind?,
    onKind: (Kind?) -> Unit,
    tags: List<String>,
    tag: String?,
    onTag: (String?) -> Unit,
) = Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
    if (all.size > FEW || search.isNotEmpty()) Search(search, onSearch)
    val kinds = Kind.entries.filter { one -> all.any { it.kind == one } }
    if (kinds.size > 1) {
        val options = listOf<Pair<Kind?, String>>(null to "${stringResource(R.string.filter_all)} ${all.size}") +
            kinds.map { one -> one to "${one.short} ${all.count { it.kind == one }}" }
        Segments(options, kind, onChoose = onKind)
    }
    if (tags.isNotEmpty()) TagFilter(tags, tag, onTag)
    if (tag != null) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Muted("$tag: ${shown.size} / ${all.size}", Modifier.weight(1f))
            TogetherMenu(model, session, tag, shown)
        }
    }
    if (shown.isEmpty() && session.workloads.value != null) {
        Muted(stringResource(if (all.isEmpty()) R.string.workloads_empty else R.string.nothing_found))
    }
}

/** A host with the memory it has given away, and everything that runs on it. */
@Composable
private fun HostPanel(model: AppModel, session: Session, host: Host?, name: String, workloads: List<WorkloadItem>) {
    var limit by rememberSaveable(name) { mutableStateOf(MANY) }
    Card(padding = PaddingValues(0.dp)) {
        Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 14.dp, bottom = 14.dp), Arrangement.spacedBy(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(
                    name,
                    Modifier.weight(1f, fill = false),
                    style = MaterialTheme.typography.titleMedium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (host != null) {
                    val (text, color) = condition(host)
                    Condition(text, color)
                }
                Spacer(Modifier.weight(1f))
                if (host?.online == true) {
                    val memory = "${formatBytes(host.memoryUsed.toLong())} / ${formatBytes(host.memoryTotal.toLong())}"
                    Number(memory, color = WhiteR.colors.muted, style = MaterialTheme.typography.bodySmall)
                }
            }
            if (host?.online == true) {
                MemoryMap(session, host, workloads.filter { it.host == host.name })
                val health = host.healthPct.toFloat()
                if (health < 80) Muted("${stringResource(R.string.disk_health)}: ${formatPercent(health)}", color = WhiteR.colors.warn)
            }
        }
        // A few more are not worth another tap.
        val visible = if (workloads.size > limit + 3) workloads.take(limit) else workloads
        visible.forEach { one ->
            Line()
            WorkloadRow(model, session, one)
        }
        if (workloads.isEmpty()) {
            Line()
            Muted(stringResource(R.string.host_empty), Modifier.padding(horizontal = 16.dp, vertical = 14.dp))
        }
        if (visible.size < workloads.size) {
            Line()
            Box(Modifier.fillMaxWidth().clickable { limit += MORE }.heightIn(min = 48.dp), contentAlignment = Alignment.Center) {
                Text(stringResource(R.string.map_more, workloads.size - visible.size), style = MaterialTheme.typography.labelLarge)
            }
        }
    }
}

/**
 * Who has how much of the memory of a host: one block for each workload, the largest first, then
 * what the host needs itself, then what is left.
 */
@Composable
private fun MemoryMap(session: Session, host: Host, workloads: List<WorkloadItem>) {
    val colors = WhiteR.colors
    val whole = host.memoryTotal.toLong().coerceAtLeast(1)
    val blocks = workloads.mapNotNull { one -> session.memoryUsed(one)?.takeIf { it > 0 }?.let { one to it } }
        .sortedWith(compareByDescending<Pair<WorkloadItem, Long>> { it.second }.thenBy { it.first.vmid })
    val named = blocks.sumOf { it.second }
    val used = host.memoryUsed.toLong().coerceAtLeast(named).coerceAtMost(whole)
    val rest = used - named.coerceAtMost(used)
    val free = whole - used
    val about = "${stringResource(R.string.memory)}: ${formatBytes(used)} / ${formatBytes(whole)}"
    Row(
        Modifier.fillMaxWidth().height(34.dp).clip(MaterialTheme.shapes.extraSmall).clearAndSetSemantics { contentDescription = about },
        horizontalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        blocks.forEach { (one, amount) ->
            Block(amount.toFloat() / whole, colors.metal) {
                Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    BlockText(one.name, colors.onMetal, FontWeight.SemiBold)
                    BlockText(formatBytes(amount), colors.onMetal.copy(alpha = 0.7f), FontWeight.Medium)
                }
                BlockText(one.name, colors.onMetal, FontWeight.SemiBold)
            }
        }
        if (rest > 0) {
            val name = stringResource(if (session.project == null) R.string.memory_system else R.string.memory_others)
            Block(rest.toFloat() / whole, colors.metalRest) { BlockText(name, Color.White, FontWeight.Medium) }
        }
        if (free > 0) {
            Block(free.toFloat() / whole, colors.track, Alignment.CenterEnd) {
                BlockText(stringResource(R.string.memory_free, formatBytes(free)), colors.muted, FontWeight.Medium)
            }
        }
    }
}

@Composable
private fun androidx.compose.foundation.layout.RowScope.Block(
    share: Float,
    color: Color,
    alignment: Alignment = Alignment.CenterStart,
    content: @Composable () -> Unit,
) = Box(
    // Even the smallest one can be seen.
    Modifier.weight(share.coerceAtLeast(0.012f)).fillMaxHeight().background(color).padding(horizontal = 6.dp),
    contentAlignment = alignment,
) { Fitting(content) }

/** Shows the first of its contents that fits. Where none does, the last one is cut, unless the room is too small for any word. */
@Composable
private fun Fitting(content: @Composable () -> Unit) = Layout(content) { all, room ->
    val fitting = all.firstOrNull { it.maxIntrinsicWidth(room.maxHeight) <= room.maxWidth }
    val shown = fitting ?: all.lastOrNull()?.takeIf { room.maxWidth >= SMALLEST.roundToPx() }
    val placed = shown?.measure(room.copy(minWidth = 0, minHeight = 0))
    layout(placed?.width ?: 0, placed?.height ?: 0) { placed?.place(0, 0) }
}

/** A block narrower than this has no words. */
private val SMALLEST = 44.dp

@Composable
private fun BlockText(text: String, color: Color, weight: FontWeight) = Text(
    text,
    color = color,
    maxLines = 1,
    softWrap = false,
    overflow = TextOverflow.Ellipsis,
    style = MaterialTheme.typography.labelSmall.copy(fontWeight = weight, fontFeatureSettings = "tnum"),
)

@Composable
private fun WorkloadRow(model: AppModel, session: Session, workload: WorkloadItem) = Row(
    Modifier
        .fillMaxWidth()
        .clickable { model.page = Page.Workload(workload.vmid) }
        .heightIn(min = 60.dp)
        .padding(start = 16.dp, end = if (session.canOperate) 4.dp else 16.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(12.dp),
) {
    val colors = WhiteR.colors
    val state = if (workload.isTemplate) stringResource(R.string.template) else name(workload.status)
    val color = if (workload.isTemplate) colors.muted else color(workload.status, colors)
    Symbol(workload.icon)
    Column(Modifier.weight(1f)) {
        Text(workload.name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
        val isUnusual = color == colors.err || color == colors.warn
        Muted(
            (listOf(state, "${workload.kind.short} ${workload.vmid}") + workload.tags).joinToString(),
            color = if (isUnusual) color else colors.muted,
            lines = 1,
        )
    }
    val cpu = session.cpuShare(workload)?.takeIf { workload.status == Status.RUNNING }
    if (cpu != null) {
        Column(horizontalAlignment = Alignment.End) {
            Number(formatPercent(cpu * 100), color = if (colors.isHigh(cpu)) colors.warn else colors.text)
            Number(formatBytes(session.memoryUsed(workload) ?: 0), color = colors.muted, style = MaterialTheme.typography.bodySmall)
        }
    }
    Dot(color)
    WorkloadMenu(model, session, workload, isShort = false)
}

/** The whole cluster, with how its load was a moment ago. */
@Composable
private fun ClusterCard(session: Session, hosts: List<Host>) {
    val colors = WhiteR.colors
    val locale = LocalConfiguration.current.locales[0]
    val online = hosts.filter { it.online }
    val watts = hosts.mapNotNull { it.watts }.takeIf { it.isNotEmpty() }?.sum()
    Card(
        title = session.state.value?.name ?: session.saved.name,
        right = { Muted(listOfNotNull(stringResource(R.string.hosts_count, online.size), watts?.let { "%.0f W".format(locale, it) }).joinToString()) },
    ) {
        val cpu = online.takeIf { it.isNotEmpty() }?.map { it.cpuPct }?.average()?.toFloat()
        Trend(stringResource(R.string.kpi_cpu), cpu?.let { formatPercent(it) }, null, session.cpuHistory, colors.cpu)
        Line(Modifier.padding(vertical = 12.dp))
        val used = online.sumOf { it.memoryUsed.toLong() }
        val total = online.sumOf { it.memoryTotal.toLong() }
        val share = if (total > 0) formatPercent(used * 100f / total) else null
        Trend(stringResource(R.string.memory), share, "${formatBytes(used)} / ${formatBytes(total)}", session.memoryHistory, colors.memory)
    }
}

/** A number with its name, and how it was a moment ago. */
@Composable
private fun Trend(name: String, value: String?, about: String?, values: List<Float>, color: Color) = Column(
    verticalArrangement = Arrangement.spacedBy(8.dp),
) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Text(name, Modifier.width(84.dp), WhiteR.colors.muted, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodyMedium)
        Number(value ?: "\u2013", style = MaterialTheme.typography.titleMedium)
        about?.let { Muted(it, lines = 1) }
    }
    Spark(values, color)
}

/** The number itself is above it. */
@Composable
private fun Spark(values: List<Float>, color: Color) = Canvas(Modifier.fillMaxWidth().height(40.dp).clearAndSetSemantics {}) {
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
            Forecast(pool)
        }
    } else {
        Row {
            Text(pool.name, Modifier.weight(1f), WhiteR.colors.muted, style = MaterialTheme.typography.bodyMedium)
            Condition(stringResource(R.string.host_offline), WhiteR.colors.err)
        }
    }
}

/** When it will be full if it goes on like this. */
@Composable
private fun Forecast(pool: Pool) {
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
