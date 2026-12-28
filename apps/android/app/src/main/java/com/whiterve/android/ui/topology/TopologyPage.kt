package com.whiterve.android.ui.topology

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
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
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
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
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.Page
import com.whiterve.android.R
import com.whiterve.android.bridge.Kind
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.Badge
import com.whiterve.android.ui.Card
import com.whiterve.android.ui.Condition
import com.whiterve.android.ui.Dot
import com.whiterve.android.ui.Fact
import com.whiterve.android.ui.Measure
import com.whiterve.android.ui.Meter
import com.whiterve.android.ui.Muted
import com.whiterve.android.ui.Number
import com.whiterve.android.ui.Picture
import com.whiterve.android.ui.Refreshed
import com.whiterve.android.ui.Search
import com.whiterve.android.ui.Secondary
import com.whiterve.android.ui.SubpageHead
import com.whiterve.android.ui.Tool
import com.whiterve.android.ui.Trouble
import com.whiterve.android.ui.WorkloadMenu
import com.whiterve.android.ui.about
import com.whiterve.android.ui.addressesOf
import com.whiterve.android.ui.badges
import com.whiterve.android.ui.color
import com.whiterve.android.ui.condition
import com.whiterve.android.ui.cpuShare
import com.whiterve.android.ui.describe
import com.whiterve.android.ui.formatBytes
import com.whiterve.android.ui.formatPercent
import com.whiterve.android.ui.icon
import com.whiterve.android.ui.isRunning
import com.whiterve.android.ui.isVm
import com.whiterve.android.ui.memoryShare
import com.whiterve.android.ui.memoryUsed
import com.whiterve.android.ui.name
import com.whiterve.android.ui.openBest
import com.whiterve.android.ui.theme.WhiteR

/** More workloads than this beside a network are only shown when someone asks for them. */
private const val MANY = 18
private const val SPARE = 4

private class Scene(
    val survey: Survey,
    val session: Session,
    val chosen: Key?,
    /** What stays bright, or `null` for everything. */
    private val lit: Set<Key>?,
    val onChoose: (Key) -> Unit,
) {
    fun isLit(key: Key) = lit == null || key in lit
}

/** Who is connected to whom. */
@Composable
fun TopologyPage(model: AppModel, session: Session, onBack: () -> Unit) {
    var key by rememberSaveable { mutableStateOf<Key?>(null) }
    var search by rememberSaveable { mutableStateOf("") }
    val survey = Survey(
        session.shown,
        session.networks.value.orEmpty(),
        session.hosts,
        session.tunnels.value.orEmpty(),
        session.tailnet.value,
        session.publications.value.orEmpty(),
        session.health.value?.host,
    )
    // Someone may have deleted it.
    val chosen = key?.takeIf(survey::has)
    val lit = when {
        chosen != null -> survey.reach(chosen)
        search.isNotBlank() -> survey.matching(search, session::addressesOf)
        else -> null
    }
    val scene = Scene(survey, session, chosen, lit) { key = if (it == chosen) null else it }
    BackHandler(chosen != null) { key = null }
    Column {
        Box(Modifier.weight(1f)) {
            Refreshed(session, Topic.MAP) {
                item(key = "head") { SubpageHead(stringResource(R.string.topology), stringResource(R.string.topology_hint), onBack) }
                item(key = "search") {
                    Search(search) {
                        search = it
                        key = null
                    }
                }
                val problems = listOfNotNull(session.state.problem, session.workloads.problem, session.networks.problem).distinct()
                if (problems.isNotEmpty()) item(key = "problems") { Column { problems.forEach { Trouble(it) } } }
                if (lit?.isEmpty() == true) item(key = "nothing") { Muted(stringResource(R.string.nothing_found)) }
                if (survey.ways.isNotEmpty() || survey.cards.isNotEmpty()) {
                    item(key = "outside") { Group(stringResource(R.string.map_outside)) { Outside(scene) } }
                }
                if (survey.networks.isNotEmpty()) {
                    item(key = "networks") {
                        Group(stringResource(R.string.networks), survey.networks.size) { Networks(scene) }
                    }
                }
                item(key = "hosts") { GroupTitle(stringResource(R.string.hosts), survey.hosts.size) }
                items(survey.hosts.size, key = { "host ${survey.hosts[it].known.name}" }) { HostBox(scene, survey.hosts[it]) }
            }
        }
        if (chosen != null) Dock(model, scene, chosen) { key = null }
    }
}

@Composable
private fun Group(title: String, count: Int? = null, content: @Composable ColumnScope.() -> Unit) = Column(
    verticalArrangement = Arrangement.spacedBy(10.dp),
) {
    GroupTitle(title, count)
    content()
}

@Composable
private fun GroupTitle(title: String, count: Int?) = Row(
    Modifier.padding(top = 8.dp).semantics(mergeDescendants = true) { heading() },
    horizontalArrangement = Arrangement.spacedBy(6.dp),
) {
    Text(title, color = WhiteR.colors.muted, style = MaterialTheme.typography.labelMedium)
    count?.let { Muted(it.toString()) }
}

/** Two of them beside each other, as high as the higher one. */
@Composable
private fun <T> Pairs(all: List<T>, content: @Composable (T, Modifier) -> Unit) = all.chunked(2).forEach { pair ->
    Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        pair.forEach { content(it, Modifier.weight(1f).fillMaxHeight()) }
        if (pair.size == 1) Spacer(Modifier.weight(1f))
    }
}

private const val FAINT = 0.38f

@Composable
private fun Modifier.choosable(scene: Scene, key: Key, behind: Color, border: Color, shape: Shape): Modifier {
    val isChosen = scene.chosen == key
    return alpha(if (scene.isLit(key)) 1f else FAINT)
        .clip(shape)
        .background(behind)
        .border(if (isChosen) 2.dp else 1.dp, if (isChosen) WhiteR.colors.accent else border, shape)
        .selectable(isChosen) { scene.onChoose(key) }
}

@Composable
private fun Spot(
    scene: Scene,
    key: Key,
    name: String,
    modifier: Modifier,
    border: Color = WhiteR.colors.platinum,
    dot: Color? = null,
    content: @Composable ColumnScope.() -> Unit,
) = Row(
    modifier
        .choosable(scene, key, WhiteR.colors.surface, border, MaterialTheme.shapes.large)
        .heightIn(min = 60.dp)
        .padding(horizontal = 14.dp, vertical = 10.dp),
    horizontalArrangement = Arrangement.spacedBy(9.dp),
) {
    dot?.let { Dot(it, Modifier.padding(top = 6.dp)) }
    Column {
        Text(name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
        content()
    }
}

@Composable
private fun Outside(scene: Scene) = Pairs<Any>(scene.survey.ways + scene.survey.cards) { spot, modifier ->
    if (spot is WaySpot) {
        Spot(scene, Key.Way(spot.name), spot.name, modifier) {
            if (spot.isActive) {
                Muted(stringResource(R.string.map_devices, spot.devices))
            } else {
                Muted(stringResource(R.string.inactive), color = WhiteR.colors.warn)
            }
        }
    }
    if (spot is CardSpot) {
        Spot(scene, Key.Card(spot.name), spot.name, modifier) {
            Muted(stringResource(if (spot.isTunnel) R.string.map_between_hosts else R.string.map_card))
        }
    }
}

@Composable
private fun Survey.colorOf(network: String) =
    WhiteR.colors.networks.getOrElse(networks.indexOfFirst { it.name == network }) { WhiteR.colors.muted }

@Composable
private fun Networks(scene: Scene) = Pairs(scene.survey.networks) { spot, modifier ->
    val colors = WhiteR.colors
    val color = scene.survey.colorOf(spot.name)
    val border = if (spot.isBroken) colors.err else color.copy(alpha = 0.55f).compositeOver(colors.surface)
    Spot(scene, Key.Network(spot.name), spot.name, modifier, border, color) {
        if (spot.isBroken) {
            Muted(stringResource(R.string.inactive), color = colors.err)
        } else {
            spot.about?.address?.let { Muted(it, lines = 1) }
            val badges = spot.about?.badges.orEmpty()
            if (badges.isNotEmpty()) Muted(badges.joinToString(" \u00B7 "))
        }
    }
}

@Composable
private fun nameOf(link: Link) = when (link) {
    is Link.Network -> link.name
    Link.Host -> stringResource(R.string.map_through_host)
    Link.Nowhere -> stringResource(R.string.network_none)
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun HostBox(scene: Scene, spot: HostSpot) {
    val host = spot.known
    val key = Key.Host(host.name)
    val (text, color) = condition(host)
    val isChosen = scene.chosen == key
    Card(border = if (isChosen) WhiteR.colors.accent else WhiteR.colors.border, padding = PaddingValues(0.dp)) {
        Column(
            Modifier
                .alpha(if (scene.isLit(key)) 1f else FAINT)
                .selectable(isChosen) { scene.onChoose(key) }
                .padding(start = 16.dp, end = 16.dp, top = 12.dp, bottom = 4.dp),
            Arrangement.spacedBy(10.dp),
        ) {
            FlowRow(
                Modifier.fillMaxWidth(),
                Arrangement.SpaceBetween,
                Arrangement.spacedBy(4.dp),
                itemVerticalAlignment = Alignment.CenterVertically,
            ) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(
                        host.name,
                        Modifier.weight(1f, fill = false),
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Condition(text, color)
                }
                if (host.online) {
                    Row(horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                        Load(stringResource(R.string.kpi_cpu), host.cpuPct)
                        Load(stringResource(R.string.memory), host.memoryShare * 100)
                    }
                }
            }
            if (host.online) Meter(host.memoryShare)
        }
        spot.lanes.forEach { (link, workloads) -> Lane(scene, host.name, link, workloads) }
        if (spot.lanes.isEmpty()) Muted(stringResource(R.string.workloads_empty), Modifier.padding(horizontal = 16.dp, vertical = 8.dp))
        Spacer(Modifier.height(10.dp))
    }
}

@Composable
private fun Load(name: String, percent: Float) = Row(horizontalArrangement = Arrangement.spacedBy(5.dp)) {
    val colors = WhiteR.colors
    Muted(name)
    Number(formatPercent(percent), color = if (colors.isHigh(percent / 100)) colors.warn else colors.text, style = MaterialTheme.typography.labelMedium)
}

@Composable
private fun Lane(scene: Scene, host: String, link: Link, all: List<WorkloadItem>) {
    var isWhole by rememberSaveable(host, link) { mutableStateOf(false) }
    val isLong = !isWhole && all.size > MANY + SPARE
    // Nobody has to look for what is chosen.
    val shown = if (isLong) all.filterIndexed { index, one -> index < MANY || (scene.chosen != null && scene.isLit(one.key)) } else all
    Column(Modifier.padding(horizontal = 16.dp, vertical = 6.dp), Arrangement.spacedBy(6.dp)) {
        val color = if (link is Link.Network) scene.survey.colorOf(link.name) else WhiteR.colors.muted
        Badge("${nameOf(link)}  ${all.size}", Modifier.alpha(if (scene.isLit(Key.Lane(host, link))) 1f else FAINT).padding(bottom = 2.dp), color)
        shown.forEach { Tile(scene, it) }
        if (shown.size < all.size) {
            Box(
                Modifier.fillMaxWidth().clip(MaterialTheme.shapes.small).clickable { isWhole = true }.heightIn(min = 48.dp),
                contentAlignment = Alignment.Center,
            ) { Text(stringResource(R.string.map_more, all.size - shown.size), style = MaterialTheme.typography.labelLarge) }
        }
    }
}

@Composable
private fun Tile(scene: Scene, workload: WorkloadItem) = Row(
    Modifier
        .choosable(
            scene,
            workload.key,
            if (WhiteR.colors.isDark) WhiteR.colors.elevated else WhiteR.colors.canvas,
            Color.Transparent,
            MaterialTheme.shapes.small,
        )
        .fillMaxWidth()
        .heightIn(min = 48.dp)
        .padding(horizontal = 12.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(9.dp),
) {
    val colors = WhiteR.colors
    Picture(workload.icon, Modifier.size(17.dp))
    Text(
        workload.name,
        Modifier.weight(1f),
        style = MaterialTheme.typography.titleSmall,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
    if (workload.vmid in scene.survey.published) Picture(R.drawable.ic_globe, Modifier.size(16.dp), about = stringResource(R.string.map_published))
    // Further networks. The first one is above it. They are hollow, because they are not a state.
    workload.networks.drop(1).forEach { Spacer(Modifier.size(9.dp).border(2.dp, scene.survey.colorOf(it), CircleShape)) }
    val cpu = scene.session.cpuShare(workload)?.takeIf { workload.status == Status.RUNNING }
    val state = if (workload.isTemplate) stringResource(R.string.template) else name(workload.status)
    Muted(cpu?.let { formatPercent(it * 100) } ?: state, color = if (workload.status == Status.ISOLATED) colors.err else colors.muted)
    Dot(if (workload.isTemplate) colors.muted else color(workload.status, colors), Modifier.size(7.dp))
}

/** More about what is chosen, and what can be done with it. */
@Composable
private fun Dock(model: AppModel, scene: Scene, key: Key, onClose: () -> Unit) {
    val most = with(LocalDensity.current) { (LocalWindowInfo.current.containerSize.height * 0.45f).toDp() }
    val shape = MaterialTheme.shapes.medium
    Box(Modifier.padding(horizontal = 12.dp, vertical = 8.dp).semantics { liveRegion = LiveRegionMode.Polite }) {
        Column(
            Modifier
                .fillMaxWidth()
                .clip(shape)
                .background(WhiteR.colors.float)
                .border(1.dp, WhiteR.colors.floatLine, shape)
                .heightIn(max = most)
                .verticalScroll(rememberScrollState())
                .padding(start = 16.dp, end = 12.dp, top = 8.dp, bottom = 10.dp),
        ) {
            val survey = scene.survey
            when (key) {
                is Key.Workload -> survey.all.find { it.key == key }?.let { AboutWorkload(model, scene, it, onClose) }
                is Key.Network -> survey.networks.find { it.name == key.name }?.let { AboutNetwork(scene, it, onClose) }
                is Key.Host -> survey.hosts.find { it.known.name == key.name }?.let { AboutHost(it, onClose) }
                is Key.Card -> survey.cards.find { it.name == key.name }?.let { card ->
                    val kind = stringResource(if (card.isTunnel) R.string.map_between_hosts else R.string.map_card)
                    DockHead(card.name, onClose) { Muted(kind) }
                    Fact(stringResource(R.string.networks), card.networks.joinToString())
                }
                is Key.Way -> survey.ways.find { it.name == key.name }?.let { AboutWay(it, onClose) }
                is Key.Lane -> {}
            }
        }
    }
}

@Composable
private fun DockHead(title: String, onClose: () -> Unit, about: @Composable RowScope.() -> Unit) = Row(
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(12.dp),
) {
    Column(Modifier.weight(1f), Arrangement.spacedBy(4.dp)) {
        Text(title, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp), content = about)
    }
    Tool(R.drawable.ic_x, stringResource(R.string.map_clear), onClick = onClose)
}

@Composable
private fun AboutWorkload(model: AppModel, scene: Scene, workload: WorkloadItem, onClose: () -> Unit) {
    val session = scene.session
    val colors = WhiteR.colors
    DockHead(workload.name, onClose) {
        if (workload.isTemplate) {
            Condition(stringResource(R.string.template), colors.muted)
        } else {
            Condition(name(workload.status), color(workload.status, colors))
        }
        Muted(workload.about, lines = 1)
    }
    Row(Modifier.padding(top = 10.dp), verticalAlignment = Alignment.CenterVertically) {
        Secondary(stringResource(R.string.detail_about)) { model.page = Page.Workload(workload.vmid) }
        if (session.canOperate && workload.isRunning && workload.kind != Kind.STACK) {
            val about = if (workload.isVm) R.string.console_screen else R.string.console_shell
            Tool(if (workload.isVm) R.drawable.ic_monitor else R.drawable.ic_terminal, stringResource(about)) {
                model.openBest(session, workload)
            }
        }
        WorkloadMenu(model, session, workload, isShort = false)
    }
    val cpu = session.cpuShare(workload)
    if (cpu != null) {
        val used = session.memoryUsed(workload) ?: 0
        val total = workload.memory.toLong().coerceAtLeast(1)
        Row(Modifier.padding(top = 10.dp, bottom = 6.dp, end = 8.dp), horizontalArrangement = Arrangement.spacedBy(20.dp)) {
            Measure(stringResource(R.string.kpi_cpu), formatPercent(cpu * 100), cpu, Modifier.weight(1f))
            Measure(stringResource(R.string.memory), "${formatBytes(used)} / ${formatBytes(total)}", used.toFloat() / total, Modifier.weight(1.4f))
        }
    }
    Fact(stringResource(R.string.network), workload.links.map { nameOf(it) }.joinToString())
    session.addressesOf(workload).takeIf { it.isNotEmpty() }?.let { Fact(stringResource(R.string.address), it.joinToString("\n")) }
    scene.survey.published[workload.vmid]?.let { Fact(stringResource(R.string.map_published), it.joinToString("\n")) }
}

@Composable
private fun AboutNetwork(scene: Scene, spot: NetworkSpot, onClose: () -> Unit) {
    val about = spot.about
    DockHead(spot.name, onClose) {
        if (about != null) {
            val text = stringResource(if (about.active) R.string.active else R.string.inactive)
            Condition(text, if (about.active) WhiteR.colors.ok else WhiteR.colors.err)
            about.badges.forEach { Badge(it) }
        }
    }
    if (about != null) {
        Fact(stringResource(R.string.connection), describe(about.link))
        about.address?.let { Fact(stringResource(R.string.address), it) }
        about.description.ifBlank { null }?.let { Fact(stringResource(R.string.description), it) }
        about.error?.let { Fact(stringResource(R.string.map_problem), it, color = WhiteR.colors.err) }
    }
    Fact(stringResource(R.string.workloads), scene.survey.all.count { spot.name in it.networks }.toString())
}

@Composable
private fun AboutHost(spot: HostSpot, onClose: () -> Unit) {
    val host = spot.known
    val (text, color) = condition(host)
    DockHead(host.name, onClose) { Condition(text, color) }
    if (host.online) {
        Row(Modifier.padding(top = 10.dp, bottom = 6.dp, end = 8.dp), horizontalArrangement = Arrangement.spacedBy(20.dp)) {
            Measure(stringResource(R.string.kpi_cpu), formatPercent(host.cpuPct), host.cpuPct / 100, Modifier.weight(1f))
            val memory = "${formatBytes(host.memoryUsed.toLong())} / ${formatBytes(host.memoryTotal.toLong())}"
            Measure(stringResource(R.string.memory), memory, host.memoryShare, Modifier.weight(1.4f))
        }
    }
    val all = spot.lanes.flatMap { it.second }.filter { !it.isTemplate }
    Fact(stringResource(R.string.workloads), stringResource(R.string.running_of, all.count { it.isRunning }, all.size))
}

@Composable
private fun AboutWay(way: WaySpot, onClose: () -> Unit) {
    val colors = WhiteR.colors
    DockHead(way.name, onClose) {
        Condition(stringResource(if (way.isActive) R.string.active else R.string.inactive), if (way.isActive) colors.ok else colors.warn)
        Muted(way.kind, lines = 1)
    }
    way.address?.let { Fact(stringResource(R.string.address), it) }
    Fact(stringResource(R.string.devices), way.devices.toString())
    Fact(stringResource(R.string.host), way.host)
    way.problem?.let { Fact(stringResource(R.string.map_problem), it, color = colors.warn) }
}
