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
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.wrapContentHeight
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
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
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
import com.whiterve.android.ui.Line
import com.whiterve.android.ui.Measure
import com.whiterve.android.ui.Muted
import com.whiterve.android.ui.Number
import com.whiterve.android.ui.PageHead
import com.whiterve.android.ui.Picture
import com.whiterve.android.ui.Refreshed
import com.whiterve.android.ui.Search
import com.whiterve.android.ui.Secondary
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

/** The page says what is on the map in place of its name. */
@Composable
private fun verdict(survey: Survey): String {
    if (survey.all.isEmpty() && survey.hosts.isEmpty()) return stringResource(R.string.topology)
    return listOf(
        pluralStringResource(R.plurals.count_workloads, survey.all.size, survey.all.size),
        pluralStringResource(R.plurals.count_hosts, survey.hosts.size, survey.hosts.size),
        pluralStringResource(R.plurals.count_networks, survey.networks.size, survey.networks.size),
    ).joinToString()
}

/** Who is connected to whom: one lane for each network, with the hosts below it and their workloads. */
@Composable
fun TopologyPage(model: AppModel, session: Session) {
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
                item(key = "head") { PageHead(verdict(survey), stringResource(R.string.topology_hint)) }
                item(key = "search") {
                    Search(search) {
                        search = it
                        key = null
                    }
                }
                val problems = listOfNotNull(session.state.problem, session.workloads.problem, session.networks.problem).distinct()
                if (problems.isNotEmpty()) item(key = "problems") { Column { problems.forEach { Trouble(it) } } }
                if (lit?.isEmpty() == true) item(key = "nothing") { Muted(stringResource(R.string.nothing_found)) }
                if (survey.hosts.isNotEmpty()) item(key = "hosts") { Hosts(scene) }
                val links = survey.networks.map { Link.Network(it.name) } + Link.Host + Link.Nowhere
                links.forEach { link ->
                    val drops = survey.hosts.mapNotNull { spot -> spot.lanes.find { it.first == link }?.let { spot.known.name to it.second } }
                    // Every network is there. The other two only while something uses them.
                    if (link is Link.Network || drops.isNotEmpty()) item(key = "lane $link") { Lane(scene, link, drops) }
                }
                if (survey.ways.isNotEmpty()) item(key = "management") { Management(scene) }
            }
        }
        if (chosen != null) Dock(model, scene, chosen) { key = null }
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
private fun Survey.colorOf(network: String) =
    WhiteR.colors.networks.getOrElse(networks.indexOfFirst { it.name == network }) { WhiteR.colors.muted }

@Composable
private fun nameOf(link: Link) = when (link) {
    is Link.Network -> link.name
    Link.Host -> stringResource(R.string.map_through_host)
    Link.Nowhere -> stringResource(R.string.network_none)
}

/** Every host with its load, to choose all that runs on it at once. */
@Composable
private fun Hosts(scene: Scene) = Card(padding = PaddingValues(0.dp)) {
    scene.survey.hosts.forEachIndexed { index, spot ->
        val host = spot.known
        val key = Key.Host(host.name)
        val isChosen = scene.chosen == key
        val (text, color) = condition(host)
        if (index > 0) Line()
        Row(
            Modifier
                .fillMaxWidth()
                .background(if (isChosen) WhiteR.colors.pressed else Color.Transparent)
                .selectable(isChosen) { scene.onChoose(key) }
                .alpha(if (scene.isLit(key)) 1f else FAINT)
                .heightIn(min = 52.dp)
                .padding(horizontal = 16.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(
                host.name,
                Modifier.weight(1f, fill = false),
                style = MaterialTheme.typography.titleSmall,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Condition(text, color)
            Spacer(Modifier.weight(1f))
            if (host.online) {
                Load(stringResource(R.string.kpi_cpu), host.cpuPct)
                Load(stringResource(R.string.memory), host.memoryShare * 100)
            }
        }
    }
}

@Composable
private fun Load(name: String, percent: Float) = Row(horizontalArrangement = Arrangement.spacedBy(5.dp)) {
    val colors = WhiteR.colors
    Text(name, color = colors.muted, style = MaterialTheme.typography.labelSmall)
    Number(formatPercent(percent), color = if (colors.isHigh(percent / 100)) colors.warn else colors.text, style = MaterialTheme.typography.labelSmall)
}

/** The name of a lane on its color, as on the desktop. */
@Composable
private fun Plate(name: String, color: Color, modifier: Modifier = Modifier) = Text(
    name,
    modifier
        .clip(MaterialTheme.shapes.extraSmall)
        .background(color.copy(alpha = 0.16f).compositeOver(WhiteR.colors.surface))
        .heightIn(min = 34.dp)
        .wrapContentHeight()
        .padding(horizontal = 10.dp),
    color = if (color == WhiteR.colors.muted) WhiteR.colors.text else color,
    maxLines = 1,
    overflow = TextOverflow.Ellipsis,
    style = MaterialTheme.typography.titleSmall.copy(fontWeight = FontWeight.SemiBold),
)

/** What leads out of the cluster, or to its other hosts. */
@Composable
private fun Way(scene: Scene, key: Key, icon: Int, name: String, about: String, isWrong: Boolean = false) = Row(
    Modifier
        .choosable(scene, key, WhiteR.colors.canvas, WhiteR.colors.border, MaterialTheme.shapes.small)
        .heightIn(min = 44.dp)
        .padding(start = 10.dp, end = 12.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(8.dp),
) {
    Picture(icon, Modifier.size(17.dp))
    Text(name, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
    Muted(about, color = if (isWrong) WhiteR.colors.warn else WhiteR.colors.muted, lines = 1)
}

/** The workloads of one host hang on the line of their network. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Drop(scene: Scene, host: String, link: Link?, color: Color, content: @Composable () -> Unit) = Column(
    verticalArrangement = Arrangement.spacedBy(8.dp),
) {
    val isLit = link == null || scene.isLit(Key.Lane(host, link)) || scene.isLit(Key.Host(host))
    Text(host, Modifier.alpha(if (isLit) 1f else FAINT), WhiteR.colors.muted, style = MaterialTheme.typography.labelSmall)
    FlowRow(
        Modifier
            .fillMaxWidth()
            .drawBehind { drawRect(color.copy(alpha = if (isLit) 1f else FAINT), Offset.Zero, Size(2.dp.toPx(), size.height)) }
            .padding(start = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) { content() }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Lane(scene: Scene, link: Link, drops: List<Pair<String, List<WorkloadItem>>>) {
    val colors = WhiteR.colors
    val survey = scene.survey
    val spot = (link as? Link.Network)?.let { one -> survey.networks.find { it.name == one.name } }
    val color = if (link is Link.Network) survey.colorOf(link.name) else colors.muted
    Card {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                if (link is Link.Network) {
                    val key = Key.Network(link.name)
                    val isChosen = scene.chosen == key
                    Plate(
                        link.name,
                        color,
                        Modifier
                            .alpha(if (scene.isLit(key)) 1f else FAINT)
                            .then(if (isChosen) Modifier.border(2.dp, colors.accent, MaterialTheme.shapes.extraSmall) else Modifier)
                            .selectable(isChosen) { scene.onChoose(key) },
                    )
                } else {
                    Plate(nameOf(link), color)
                }
                Column(Modifier.weight(1f)) {
                    when {
                        link == Link.Host -> Muted(stringResource(R.string.map_shared_about))
                        link == Link.Nowhere -> Muted(stringResource(R.string.map_isolated_about))
                        spot?.isBroken == true -> Muted(stringResource(R.string.inactive), color = colors.err)
                        else -> {
                            val facts = listOfNotNull(spot?.about?.address) + spot?.about?.badges.orEmpty()
                            if (facts.isNotEmpty()) Muted(facts.joinToString(), lines = 2)
                        }
                    }
                }
            }
            val cards = if (link is Link.Network) survey.cards.filter { link.name in it.networks } else emptyList()
            if (cards.isNotEmpty()) {
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    cards.forEach { card ->
                        val icon = if (card.isTunnel) R.drawable.ic_workflow else R.drawable.ic_plug
                        Way(scene, Key.Card(card.name), icon, card.name, stringResource(if (card.isTunnel) R.string.map_tunnel else R.string.map_card))
                    }
                }
            }
            drops.forEach { (host, workloads) -> Drop(scene, host, link, color) { Chips(scene, host, link, workloads) } }
        }
    }
}

@Composable
private fun Chips(scene: Scene, host: String, link: Link, all: List<WorkloadItem>) {
    var isWhole by rememberSaveable(host, link) { mutableStateOf(false) }
    val isLong = !isWhole && all.size > MANY + SPARE
    // Nobody has to look for what is chosen.
    val shown = if (isLong) all.filterIndexed { index, one -> index < MANY || (scene.chosen != null && scene.isLit(one.key)) } else all
    shown.forEach { Chip(scene, it) }
    if (shown.size < all.size) {
        Box(
            Modifier.clip(MaterialTheme.shapes.small).clickable { isWhole = true }.heightIn(min = 44.dp).padding(horizontal = 10.dp),
            contentAlignment = Alignment.Center,
        ) { Text(stringResource(R.string.map_more, all.size - shown.size), style = MaterialTheme.typography.labelLarge) }
    }
}

@Composable
private fun Chip(scene: Scene, workload: WorkloadItem) = Row(
    Modifier
        .choosable(scene, workload.key, WhiteR.colors.canvas, WhiteR.colors.border, MaterialTheme.shapes.small)
        .heightIn(min = 44.dp)
        .padding(start = 10.dp, end = 12.dp),
    verticalAlignment = Alignment.CenterVertically,
    horizontalArrangement = Arrangement.spacedBy(8.dp),
) {
    val colors = WhiteR.colors
    Picture(workload.icon, Modifier.size(17.dp))
    Text(
        workload.name,
        Modifier.weight(1f, fill = false),
        style = MaterialTheme.typography.titleSmall,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
    if (workload.vmid in scene.survey.published) Picture(R.drawable.ic_globe, Modifier.size(16.dp), about = stringResource(R.string.map_published))
    // Further networks. The first one is above it. They are hollow, because they are not a state.
    workload.networks.drop(1).forEach { Spacer(Modifier.size(9.dp).border(2.dp, scene.survey.colorOf(it), CircleShape)) }
    val color = if (workload.isTemplate) colors.muted else color(workload.status, colors)
    Dot(color)
    // Only what does not run says so in words.
    if (workload.isTemplate || workload.status != Status.RUNNING) {
        val state = if (workload.isTemplate) stringResource(R.string.template) else name(workload.status)
        Muted(state, color = if (color == colors.err || color == colors.warn) color else colors.muted, lines = 1)
    }
}

/** The ways in from outside, which lead to the cluster itself and not to a workload. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Management(scene: Scene) = Card {
    val colors = WhiteR.colors
    val ways = scene.survey.ways
    Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            Plate(stringResource(R.string.map_management), colors.muted)
            Muted(stringResource(R.string.map_management_about), Modifier.weight(1f))
        }
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            ways.forEach { way ->
                val about = if (way.isActive) stringResource(R.string.map_devices, way.devices) else stringResource(R.string.inactive)
                Way(scene, Key.Way(way.name), R.drawable.ic_lock, way.name, about, isWrong = !way.isActive)
            }
        }
        ways.map { it.host }.distinct().forEach { host ->
            Drop(scene, host, null, colors.muted) {
                Row(
                    Modifier.heightIn(min = 44.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    Picture(R.drawable.ic_globe, Modifier.size(17.dp))
                    Text(stringResource(R.string.map_web_ui), color = colors.secondary, style = MaterialTheme.typography.titleSmall)
                }
            }
        }
    }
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
