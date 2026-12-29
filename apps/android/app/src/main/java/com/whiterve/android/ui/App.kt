@file:OptIn(ExperimentalLayoutApi::class)

package com.whiterve.android.ui

import androidx.activity.compose.BackHandler
import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.SaveableStateHolder
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import com.whiterve.android.AppModel
import com.whiterve.android.Job
import com.whiterve.android.Page
import com.whiterve.android.Phase
import com.whiterve.android.Progress
import com.whiterve.android.R
import com.whiterve.android.data.Session
import com.whiterve.android.ui.console.ConsoleScreen
import com.whiterve.android.ui.theme.WhiteR
import com.whiterve.android.ui.topology.TopologyPage

enum class Tab(@param:StringRes val label: Int, @param:DrawableRes val icon: Int) {
    OVERVIEW(R.string.tab_overview, R.drawable.ic_layout_dashboard),
    TOPOLOGY(R.string.topology, R.drawable.ic_waypoints),
    APPS(R.string.tab_apps, R.drawable.ic_store),
    BACKUP(R.string.tab_backup, R.drawable.ic_archive_restore),
    MENU(R.string.tab_menu, R.drawable.ic_menu),
}

@Composable
fun App(model: AppModel) {
    val console = model.console
    if (console != null) {
        ConsoleScreen(model, console)
        return
    }
    Box(Modifier.fillMaxSize().background(WhiteR.colors.canvas)) {
        when (val phase = model.phase) {
            is Phase.Starting -> CircularProgressIndicator(Modifier.align(Alignment.Center).size(28.dp), strokeWidth = 2.dp)
            is Phase.LoggedOut -> LoginScreen(model)
            is Phase.Locked -> LockedScreen(model, phase.cluster)
            is Phase.Unreachable -> UnreachableScreen(model, phase)
            is Phase.NeedsPassword -> PasswordScreen(model, phase.session)
            is Phase.Ready -> Main(model, phase.session)
        }
    }
}

@Composable
private fun Main(model: AppModel, session: Session) {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(session) { lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { session.follow() } }
    // Whoever comes back finds a page as it was.
    val states = rememberSaveableStateHolder()

    val page = model.page
    BackHandler(page != null) { model.page = null }
    when (page) {
        is Page.Workload -> WithJobs(model) { WorkloadPage(model, session, page.vmid) }
        is Page.Create -> CreatePage(model, session)
        is Page.Install -> InstallPage(model, session, page.app)
        is Page.Notices -> WithJobs(model) { NoticesPage(model, session) }
        null -> Tabs(model, session, states)
    }
}

@Composable
private fun WithJobs(model: AppModel, content: @Composable () -> Unit) = Column(Modifier.fillMaxSize().safeDrawingPadding()) {
    Box(Modifier.weight(1f)) { content() }
    Jobs(model)
}

@Composable
private fun Tabs(model: AppModel, session: Session, states: SaveableStateHolder) {
    val tab = model.tab
    val menu = model.menu.takeIf { tab == Tab.MENU }
    BackHandler(tab != Tab.OVERVIEW) { if (menu != null) model.menu = null else model.tab = Tab.OVERVIEW }
    Column(Modifier.fillMaxSize()) {
        TopBar(model, session)
        val sides = WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal)
        Box(Modifier.weight(1f).windowInsetsPadding(sides)) {
            states.SaveableStateProvider("$tab $menu") {
                when (tab) {
                    Tab.OVERVIEW -> OverviewTab(model, session)
                    Tab.TOPOLOGY -> TopologyPage(model, session)
                    Tab.APPS -> AppsTab(model, session)
                    Tab.BACKUP -> BackupTab(model, session)
                    Tab.MENU -> MenuTab(model, session, menu)
                }
            }
        }
        Jobs(model)
        // The keyboard needs the room more than the bar does.
        if (!WindowInsets.isImeVisible) BottomBar(tab) { chosen ->
            // Another tap leads back to its beginning.
            if (chosen == Tab.MENU && tab == Tab.MENU) model.menu = null
            model.tab = chosen
        } else Spacer(Modifier.imePadding())
    }
}

/** Where someone is: a bar above the page, its picture in the accent, and its name in the color of text. */
@Composable
private fun BottomBar(tab: Tab, onChoose: (Tab) -> Unit) = Column(Modifier.background(WhiteR.colors.canvas)) {
    Line(color = WhiteR.colors.border)
    Row(Modifier.navigationBarsPadding().selectableGroup()) {
        Tab.entries.forEach { entry ->
            val isHere = entry == tab
            val color = if (isHere) WhiteR.colors.text else WhiteR.colors.muted
            val accent = WhiteR.colors.accent
            Column(
                Modifier
                    .weight(1f)
                    .selectable(isHere, role = Role.Tab) { onChoose(entry) }
                    .drawBehind {
                        val width = 36.dp.toPx()
                        if (isHere) drawRect(accent, Offset((size.width - width) / 2, 0f), Size(width, 3.dp.toPx()))
                    }
                    .heightIn(min = 62.dp)
                    .padding(horizontal = 2.dp, vertical = 9.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(5.dp, Alignment.CenterVertically),
            ) {
                Icon(painterResource(entry.icon), null, Modifier.size(22.dp), if (isHere) accent else color)
                Text(
                    stringResource(entry.label),
                    color = color,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.labelSmall,
                )
            }
        }
    }
}

@Composable
private fun TopBar(model: AppModel, session: Session) = Column(
    Modifier.fillMaxWidth().background(WhiteR.colors.canvas).statusBarsPadding(),
) {
    Row(
        Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 8.dp, bottom = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        if (session.projects.size > 1) {
            Emblem(30.dp)
            ProjectChooser(session, Modifier.weight(1f))
        } else {
            Lockup()
            Spacer(Modifier.weight(1f))
        }
        Bell(session) { model.page = Page.Notices }
        if (session.canOperate) {
            val colors = IconButtonDefaults.filledIconButtonColors(Color.Transparent, WhiteR.colors.onAccent)
            val shape = MaterialTheme.shapes.small
            val metal = Modifier.size(44.dp).clip(shape).background(WhiteR.colors.metal, shape)
            FilledIconButton({ model.page = Page.Create }, metal, shape = shape, colors = colors) {
                Icon(painterResource(R.drawable.ic_plus), stringResource(R.string.create_title), Modifier.size(20.dp))
            }
        }
    }
    Line(color = WhiteR.colors.border)
    if (session.isLive == false) {
        Row(
            Modifier.fillMaxWidth().background(WhiteR.colors.canvas).padding(horizontal = 16.dp, vertical = 9.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Dot(WhiteR.colors.warn)
            Muted(stringResource(R.string.connection_lost), color = WhiteR.colors.text)
        }
        Line(color = WhiteR.colors.border)
    }
}

/** Shows all projects, or only one of them. */
@Composable
private fun ProjectChooser(session: Session, modifier: Modifier) = Box(modifier) {
    var isOpen by remember { mutableStateOf(false) }
    val colors = WhiteR.colors
    val shape = MaterialTheme.shapes.small
    val all = stringResource(R.string.all_projects)
    val about = "${stringResource(R.string.project)}: ${session.project ?: all}"
    Row(
        Modifier
            .fillMaxWidth()
            .clip(shape)
            .background(colors.surface)
            .border(1.dp, colors.platinum, shape)
            .clickable(role = Role.DropdownList) { isOpen = true }
            .clearAndSetSemantics {
                contentDescription = about
                role = Role.DropdownList
                onClick {
                    isOpen = true
                    true
                }
            }
            .heightIn(min = 44.dp)
            .padding(horizontal = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(session.project ?: all, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
        Picture(R.drawable.ic_chevron_down)
    }
    DropdownMenu(
        isOpen,
        { isOpen = false },
        shape = MaterialTheme.shapes.large,
        containerColor = colors.float,
        border = BorderStroke(1.dp, colors.floatLine),
    ) {
        (listOf<String?>(null) + session.projects).forEach { project ->
            DropdownMenuItem(
                { Text(project ?: all, style = MaterialTheme.typography.bodyMedium) },
                {
                    session.project = project
                    isOpen = false
                },
                trailingIcon = { if (project == session.project) Picture(R.drawable.ic_circle_check, tint = colors.text) },
            )
        }
    }
}

/** What needs someone's attention: open approvals, and problems of the cluster. */
@Composable
private fun Bell(session: Session, onOpen: () -> Unit) = Box {
    val count = session.approvals.value.orEmpty().size + session.state.value?.problems.orEmpty().size
    val name = stringResource(R.string.notices)
    Tool(R.drawable.ic_bell, if (count > 0) "$name: $count" else name, onClick = onOpen)
    if (count > 0) {
        Text(
            count.coerceAtMost(99).toString(),
            Modifier
                .align(Alignment.TopEnd)
                .padding(top = 4.dp, end = 2.dp)
                .clearAndSetSemantics {}
                .clip(CircleShape)
                .background(WhiteR.colors.accent)
                .defaultMinSize(minWidth = 18.dp)
                .padding(horizontal = 5.dp, vertical = 1.dp),
            color = WhiteR.colors.onAccent,
            textAlign = TextAlign.Center,
            style = MaterialTheme.typography.labelSmall,
        )
    }
}

/** What this phone has begun, the latest one first. */
@Composable
private fun Jobs(model: AppModel) = Column {
    model.jobs.take(3).forEach { job -> JobLine(job) { model.jobs.remove(job) } }
}

@Composable
private fun JobLine(job: Job, onDismiss: () -> Unit) {
    val colors = WhiteR.colors
    val (color, text) = when (val progress = job.progress) {
        is Progress.Working -> colors.accent to
            (progress.share?.let { formatPercent(it * 100) } ?: stringResource(R.string.job_working))
        is Progress.AwaitsApproval -> colors.warn to stringResource(R.string.job_awaits)
        is Progress.Done -> colors.ok to (progress.answer ?: stringResource(R.string.job_done))
        is Progress.Failed -> colors.err to progress.reason
    }
    Line(color = WhiteR.colors.border)
    Row(
        Modifier.fillMaxWidth().background(colors.surface).padding(start = 16.dp, end = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        val isRunning = job.progress is Progress.Working || job.progress is Progress.AwaitsApproval
        if (isRunning) CircularProgressIndicator(Modifier.size(16.dp), color, 2.dp) else Dot(color)
        Column(Modifier.weight(1f).padding(vertical = 8.dp)) {
            Text(job.title, style = MaterialTheme.typography.labelLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Muted(text, color = if (job.progress is Progress.Working) colors.muted else color, lines = 4)
        }
        // The server goes on with what it has begun.
        Tool(R.drawable.ic_x, stringResource(R.string.dismiss), onClick = onDismiss)
    }
    (job.progress as? Progress.Working)?.share?.let { Meter(it, Modifier.height(2.dp), colors.accent) }
}
