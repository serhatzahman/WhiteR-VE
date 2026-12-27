package com.whiterve.android.ui

import androidx.compose.animation.core.Animatable
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.Page
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.Approval
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkState
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.Crimson
import com.whiterve.android.ui.theme.WhiteR
import kotlin.math.roundToInt
import kotlinx.coroutines.launch

@Composable
fun OverviewTab(model: AppModel, session: Session) = Refreshed(session, Topic.OVERVIEW) {
    val approvals = session.approvals.value.orEmpty()
    if (approvals.isNotEmpty()) {
        item(key = "approvals") { Heading(stringResource(R.string.approvals), R.drawable.ic_shield_alert) }
        items(approvals.size, key = { approvals[it].id }) { ApprovalCard(model, session, approvals[it]) }
    }
    val problems = session.state.value?.problems.orEmpty()
    if (problems.isNotEmpty()) {
        item(key = "problems") {
            Card(border = WhiteR.colors.warn.copy(alpha = 0.5f)) {
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    Picture(R.drawable.ic_triangle_alert, tint = WhiteR.colors.warn)
                    Text(stringResource(R.string.problems), style = MaterialTheme.typography.titleSmall)
                }
                problems.forEach { Muted(it, Modifier.padding(top = 6.dp)) }
            }
        }
    }
    item(key = "kpis") { Kpis(session) }
    if (session.canOperate) item(key = "isolate") { IsolateCard(model, session) }
    item(key = "consoles") { Heading(stringResource(R.string.quick_consoles), R.drawable.ic_terminal) }
    item(key = "console-list") { Consoles(model, session) }
    val tasks = session.tasks.value.orEmpty().filter { it.state == WorkState.RUNNING }
    if (tasks.isNotEmpty()) {
        item(key = "tasks") { Heading(stringResource(R.string.tasks), R.drawable.ic_list_checks) }
        item(key = "task-list") {
            Card {
                tasks.forEach { task ->
                    val percent = task.share?.let { formatPercent(it * 100) }
                    Entry(task.action, detail = task.host, right = { percent?.let { Number(it) } })
                    task.share?.let { Meter(it, color = WhiteR.colors.accent) }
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
    Card(border = WhiteR.colors.warn.copy(alpha = 0.5f)) {
        val action = LocalResources.current.askedAction(approval.action)
        val target = session.workloads.value.orEmpty().find { it.id in approval.target }?.label ?: approval.target
        Text(action, style = MaterialTheme.typography.titleSmall)
        Text(target, style = MaterialTheme.typography.bodyMedium, maxLines = 2, overflow = TextOverflow.Ellipsis)
        Muted(stringResource(R.string.approval_by, approval.requestedBy, approval.project))
        Trouble(problem)
        Row(Modifier.padding(top = 10.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Secondary(stringResource(R.string.deny), Modifier.weight(1f), R.drawable.ic_x) {
                model.answer(session, approval.id, false) { problem = it }
            }
            Primary(stringResource(R.string.approve), Modifier.weight(1f), R.drawable.ic_shield_check) {
                confirm("$action: $target") { model.answer(session, approval.id, true) { problem = it } }
            }
        }
    }
}

@Composable
private fun Kpis(session: Session) {
    val summary = session.summary()
    val hosts = session.hosts
    val pools = session.pools.value.orEmpty().filter { it.online }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Trouble(session.state.problem ?: session.workloads.problem)
        Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            val isolated = summary?.isolated?.toInt() ?: 0
            Kpi(
                stringResource(R.string.kpi_workloads),
                R.drawable.ic_box,
                summary?.let { "${it.running}/${it.total}" },
                Modifier.weight(1f),
                stringResource(R.string.kpi_isolated, isolated),
                if (isolated > 0) WhiteR.colors.err else WhiteR.colors.muted,
                share = summary?.takeIf { it.total > 0u }?.let { it.running.toFloat() / it.total.toFloat() },
                color = WhiteR.colors.ok,
            )
            Kpi(
                stringResource(R.string.kpi_cpu),
                R.drawable.ic_cpu,
                summary?.cpuPct?.let { formatPercent(it) },
                Modifier.weight(1f),
                stringResource(R.string.kpi_of_hosts, hosts.count { it.online }, hosts.size),
            ) { Curve(session.cpuHistory, Modifier.fillMaxWidth().height(22.dp)) }
        }
        Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            val used = hosts.filter { it.online }.sumOf { it.memoryUsed.toLong() }
            Kpi(
                stringResource(R.string.kpi_memory),
                R.drawable.ic_memory_stick,
                summary?.memoryPct?.let { formatPercent(it) },
                Modifier.weight(1f),
                formatBytes(used),
                share = summary?.memoryPct?.let { it / 100 },
            )
            val total = pools.sumOf { it.total.toLong() }
            val free = pools.sumOf { it.free.toLong() }
            val share = if (total > 0) (total - free).toFloat() / total else null
            Kpi(
                stringResource(R.string.kpi_storage),
                R.drawable.ic_hard_drive,
                share?.let { formatPercent(it * 100) },
                Modifier.weight(1f),
                stringResource(R.string.kpi_free, formatBytes(free)),
                share = share,
            )
        }
    }
}

@Composable
private fun Kpi(
    name: String,
    icon: Int,
    value: String?,
    modifier: Modifier,
    detail: String,
    detailColor: Color = WhiteR.colors.muted,
    share: Float? = null,
    color: Color = WhiteR.colors.load(share ?: 0f),
    graph: (@Composable () -> Unit)? = null,
) = Card(modifier.fillMaxHeight()) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text(name, Modifier.weight(1f), color = WhiteR.colors.muted, style = MaterialTheme.typography.labelMedium)
        Picture(icon, Modifier.size(16.dp))
    }
    Number(value ?: "-", Modifier.padding(top = 6.dp), size = 24, bold = true)
    Spacer(Modifier.weight(1f).height(8.dp))
    if (graph != null) graph() else Meter(share ?: 0f, color = color)
    Muted(detail, Modifier.padding(top = 8.dp), detailColor, lines = 1)
}

/** Percent over time. */
@Composable
private fun Curve(points: List<Float>, modifier: Modifier) {
    val color = WhiteR.colors.accent
    Canvas(modifier) {
        if (points.size < 2) return@Canvas
        // A quiet cluster should not look like a flat line, and a busy one has to fit.
        val top = maxOf(points.max() * 1.2f, 10f)
        val line = Path()
        points.forEachIndexed { index, percent ->
            val at = Offset(size.width * index / (points.size - 1), size.height * (1 - percent / top))
            if (index == 0) line.moveTo(at.x, at.y) else line.lineTo(at.x, at.y)
        }
        val area = Path().apply {
            addPath(line)
            lineTo(size.width, size.height)
            lineTo(0f, size.height)
            close()
        }
        drawPath(area, color.copy(alpha = 0.12f))
        drawPath(line, color, style = Stroke(1.5.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round))
    }
}

@Composable
private fun IsolateCard(model: AppModel, session: Session) {
    val targets = session.workloads.value.orEmpty().filter { it.status == Status.RUNNING }
    var chosen by rememberSaveable { mutableStateOf<Int?>(null) }
    val target = targets.find { it.vmid.toInt() == chosen }
    val confirm = rememberConfirmation()
    val title = stringResource(R.string.job_isolate, target?.name.orEmpty())
    Card(border = Crimson.copy(alpha = 0.45f)) {
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
            Picture(R.drawable.ic_shield_alert, tint = Crimson)
            Text(stringResource(R.string.isolate_title), style = MaterialTheme.typography.titleSmall)
        }
        if (targets.isEmpty()) {
            Muted(stringResource(R.string.isolate_nothing), Modifier.padding(top = 6.dp))
            return@Card
        }
        Muted(stringResource(R.string.isolate_about), Modifier.padding(top = 6.dp, bottom = 6.dp))
        // Nothing is chosen beforehand, because it would often be the wrong one.
        Chooser(
            stringResource(R.string.workload),
            targets.map { it.vmid.toInt() to it.label },
            target?.vmid?.toInt(),
        ) { chosen = it }
        Slider(stringResource(R.string.isolate_slide), target != null, Modifier.padding(top = 12.dp)) {
            if (target != null) {
                confirm(title) { model.run(session, title, Action.Isolate(target.vmid)) }
            }
        }
    }
}

/** Has to be pulled to its end, which does not happen in a pocket. */
@Composable
private fun Slider(text: String, enabled: Boolean, modifier: Modifier = Modifier, onSlid: () -> Unit) {
    val scope = rememberCoroutineScope()
    val position = remember { Animatable(0f) }
    val shape = RoundedCornerShape(12.dp)
    BoxWithConstraints(
        modifier
            .fillMaxWidth()
            .alpha(if (enabled) 1f else 0.4f)
            .height(52.dp)
            .clip(shape)
            .background(Crimson.copy(alpha = 0.12f))
            .border(1.dp, Crimson.copy(alpha = 0.45f), shape)
            // Whoever cannot slide still has to confirm it.
            .clearAndSetSemantics {
                contentDescription = text
                if (enabled) {
                    onClick {
                        onSlid()
                        true
                    }
                }
            },
    ) {
        val end = with(LocalDensity.current) { (maxWidth - 52.dp).toPx() }
        val share = if (end > 0) position.value / end else 0f
        Box(
            Modifier.fillMaxHeight().width(52.dp + with(LocalDensity.current) { position.value.toDp() })
                .background(Crimson.copy(alpha = 0.25f)),
        )
        Text(
            text,
            Modifier.align(Alignment.Center).alpha(1 - share.coerceIn(0f, 1f)),
            color = Crimson,
            style = MaterialTheme.typography.labelLarge,
        )
        Box(
            Modifier
                .offset { IntOffset(position.value.roundToInt(), 0) }
                .padding(4.dp)
                .size(44.dp)
                .clip(RoundedCornerShape(9.dp))
                .background(Crimson)
                .draggable(
                    rememberDraggableState { moved ->
                        scope.launch { position.snapTo((position.value + moved).coerceIn(0f, end)) }
                    },
                    Orientation.Horizontal,
                    enabled,
                    onDragStopped = {
                        if (position.value >= end * 0.95f) onSlid()
                        position.animateTo(0f)
                    },
                ),
            contentAlignment = Alignment.Center,
        ) { Picture(R.drawable.ic_chevron_right, Modifier.size(22.dp), Color.White) }
    }
}

@Composable
private fun Consoles(model: AppModel, session: Session) {
    val running = session.workloads.value.orEmpty().filter { it.isRunning }
    Card {
        if (running.isEmpty()) Muted(stringResource(R.string.consoles_empty))
        running.take(6).forEach { workload ->
            Entry(
                workload.label,
                detail = workload.address ?: workload.tailnetName ?: workload.project,
                left = { Dot(color(workload.status, WhiteR.colors)) },
            ) {
                if (session.canOperate) {
                    if (workload.isVm) {
                        Tool(R.drawable.ic_monitor, "${stringResource(R.string.console_screen)} ${workload.name}") {
                            model.openScreen(session, workload)
                        }
                    }
                    Tool(R.drawable.ic_terminal, "${stringResource(R.string.console_shell)} ${workload.name}") {
                        // Services of a stack have shells of their own.
                        if (workload.kind == com.whiterve.android.bridge.Kind.STACK) {
                            model.page = Page.Workload(workload.vmid)
                        } else {
                            model.openShell(session, workload)
                        }
                    }
                }
            }
        }
    }
}
