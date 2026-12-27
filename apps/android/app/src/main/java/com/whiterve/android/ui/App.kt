package com.whiterve.android.ui

import androidx.activity.compose.BackHandler
import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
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

enum class Tab(@param:StringRes val label: Int, @param:DrawableRes val icon: Int) {
    OVERVIEW(R.string.tab_overview, R.drawable.ic_layout_dashboard),
    WORKLOADS(R.string.tab_workloads, R.drawable.ic_monitor),
    APPS(R.string.tab_apps, R.drawable.ic_store),
    NETWORK(R.string.tab_network, R.drawable.ic_waypoints),
    SETTINGS(R.string.tab_settings, R.drawable.ic_settings),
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

    when (val page = model.page) {
        is Page.Workload -> {
            BackHandler { model.page = null }
            WithJobs(model) { WorkloadPage(model, session, page.vmid) }
        }
        is Page.Create -> {
            BackHandler { model.page = null }
            CreatePage(model, session)
        }
        is Page.Install -> {
            BackHandler { model.page = null }
            InstallPage(model, session, page.app)
        }
        null -> Tabs(model, session)
    }
}

@Composable
private fun WithJobs(model: AppModel, content: @Composable () -> Unit) = Column(Modifier.fillMaxSize().safeDrawingPadding()) {
    Box(Modifier.weight(1f)) { content() }
    Jobs(model)
}

@Composable
private fun Tabs(model: AppModel, session: Session) {
    val tab = model.tab
    BackHandler(tab != Tab.OVERVIEW) { model.tab = Tab.OVERVIEW }
    Scaffold(
        containerColor = WhiteR.colors.canvas,
        topBar = { TopBar(model, session) { model.tab = Tab.NETWORK } },
        bottomBar = {
            Column {
                Jobs(model)
                HorizontalDivider(color = WhiteR.colors.border)
                NavigationBar(containerColor = WhiteR.colors.canvas) {
                    Tab.entries.forEach { entry ->
                        NavigationBarItem(
                            selected = tab == entry,
                            onClick = { model.tab = entry },
                            icon = { Icon(painterResource(entry.icon), null, Modifier.size(21.dp)) },
                            label = {
                                Text(
                                    stringResource(entry.label),
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    style = MaterialTheme.typography.labelSmall,
                                )
                            },
                            colors = NavigationBarItemDefaults.colors(
                                selectedIconColor = WhiteR.colors.onAccent,
                                selectedTextColor = WhiteR.colors.text,
                                indicatorColor = WhiteR.colors.accent,
                                unselectedIconColor = WhiteR.colors.muted,
                                unselectedTextColor = WhiteR.colors.muted,
                            ),
                        )
                    }
                }
            }
        },
    ) { padding ->
        Box(Modifier.padding(padding).consumeWindowInsets(padding).imePadding().fillMaxSize()) {
            when (tab) {
                Tab.OVERVIEW -> OverviewTab(model, session)
                Tab.WORKLOADS -> WorkloadsTab(model, session)
                Tab.APPS -> AppsTab(model, session)
                Tab.NETWORK -> NetworkTab(model, session)
                Tab.SETTINGS -> SettingsTab(model, session)
            }
        }
    }
}

@Composable
private fun TopBar(model: AppModel, session: Session, onTailnet: () -> Unit) = Column(
    Modifier.fillMaxWidth().background(WhiteR.colors.canvas).statusBarsPadding(),
) {
    Row(
        Modifier.fillMaxWidth().padding(start = 14.dp, end = 12.dp, top = 8.dp, bottom = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Lockup()
        Spacer(Modifier.weight(1f))
        val isConnected = session.tailnet.value?.state == TAILNET_RUNNING
        val color = if (isConnected) WhiteR.colors.ok else WhiteR.colors.muted
        val state = stringResource(if (isConnected) R.string.tailnet_connected else R.string.tailnet_disconnected)
        Badge(
            "ts0",
            color,
            Modifier.clip(RoundedCornerShape(6.dp)).clickable(onClickLabel = state, onClick = onTailnet).padding(vertical = 6.dp),
        )
        if (session.canOperate) {
            Primary(stringResource(R.string.create_short), icon = R.drawable.ic_plus) { model.page = Page.Create }
        }
    }
    HorizontalDivider(color = WhiteR.colors.border)
    if (session.isLive == false) {
        Text(
            stringResource(R.string.connection_lost),
            Modifier.fillMaxWidth().background(WhiteR.colors.warn.copy(alpha = 0.14f)).padding(6.dp),
            color = WhiteR.colors.warn,
            textAlign = TextAlign.Center,
            style = MaterialTheme.typography.labelMedium,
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
    HorizontalDivider(color = colors.border)
    Row(
        Modifier.fillMaxWidth().background(colors.surface).padding(start = 14.dp),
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
