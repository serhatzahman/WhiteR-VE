package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Text
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Kind
import com.whiterve.android.bridge.Status
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.console.PictureSession
import com.whiterve.android.ui.console.ShellSession
import com.whiterve.android.ui.theme.Tokens
import com.whiterve.android.ui.theme.WhiteR
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch

/** What Tailscale calls it. */
const val TAILNET_RUNNING = "Running"

val WorkloadItem.isVm get() = kind == Kind.VM
val WorkloadItem.isRunning get() = status == Status.RUNNING || status == Status.ISOLATED || status == Status.PAUSED
val WorkloadItem.label get() = "$vmid $name"

val WorkloadItem.icon
    get() = when (kind) {
        Kind.VM -> R.drawable.ic_monitor
        Kind.CONTAINER -> R.drawable.ic_container
        Kind.STACK -> R.drawable.ic_box
    }

fun color(status: Status, colors: Tokens): Color = when (status) {
    Status.RUNNING -> colors.ok
    Status.STOPPED, Status.UNKNOWN -> colors.muted
    Status.PAUSED, Status.MIGRATING, Status.STARTING, Status.STOPPING -> colors.warn
    Status.ISOLATED, Status.ERROR -> colors.err
}

@Composable
fun name(status: Status) = stringResource(
    when (status) {
        Status.RUNNING -> R.string.status_running
        Status.STOPPED -> R.string.status_stopped
        Status.PAUSED -> R.string.status_paused
        Status.MIGRATING -> R.string.status_migrating
        Status.ISOLATED -> R.string.status_isolated
        Status.STARTING -> R.string.status_starting
        Status.STOPPING -> R.string.status_stopping
        Status.ERROR -> R.string.status_error
        Status.UNKNOWN -> R.string.status_unknown
    },
)

/**
 * Lists keep showing what they show when something is added above it. A new request for an approval
 * would stay out of sight, so whoever is at the top stays there.
 */
private suspend fun stayAtTop(list: LazyListState) = coroutineScope {
    var isAtTop = true
    snapshotFlow { list.isScrollInProgress to list.canScrollBackward }.collect { (isMoving, isBelowTop) ->
        when {
            !isBelowTop -> isAtTop = true
            isMoving -> isAtTop = false
            isAtTop -> launch { list.animateScrollToItem(0) }
        }
    }
}

/** A page that scrolls, and that can be pulled down to look again. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Refreshed(session: Session, topics: Set<Topic>, content: LazyListScope.() -> Unit) {
    val scope = rememberCoroutineScope()
    var isBusy by remember { mutableStateOf(false) }
    val list = rememberLazyListState()
    LaunchedEffect(session, topics) { session.refresh(topics) }
    LaunchedEffect(list) { stayAtTop(list) }
    PullToRefreshBox(isBusy, {
        scope.launch {
            isBusy = true
            session.refresh(topics)
            isBusy = false
        }
    }) {
        LazyColumn(
            Modifier.fillMaxSize(),
            list,
            contentPadding = PaddingValues(14.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            content = content,
        )
    }
}

/**
 * Makes sure that it is the owner of the phone who does something. Phones without any lock
 * cannot tell, so that there is a question instead.
 */
class Confirmation(private val guard: Guard, private val launch: (suspend () -> Unit) -> Unit) {
    internal var waiting by mutableStateOf<(() -> Unit)?>(null)

    operator fun invoke(what: String, action: () -> Unit) {
        if (guard.canConfirm) launch { if (guard.confirm(what)) action() } else waiting = action
    }
}

@Composable
fun rememberConfirmation(): Confirmation {
    val guard = LocalGuard.current
    val scope = rememberCoroutineScope()
    val confirmation = remember(guard) { Confirmation(guard) { scope.launch { it() } } }
    confirmation.waiting?.let { action ->
        Question(
            stringResource(R.string.confirm_title),
            stringResource(R.string.confirm_continue),
            { confirmation.waiting = null },
            isDangerous = true,
            onConfirm = {
                confirmation.waiting = null
                action()
            },
        ) { Text(stringResource(R.string.confirm_unprotected)) }
    }
    return confirmation
}

fun AppModel.openShell(session: Session, workload: WorkloadItem, service: String? = null) = openConsole { scope ->
    ShellSession(getApplication(), service ?: workload.name, workload.isVm, scope) { columns, rows, watcher ->
        session.cluster.openTerminal(workload.vmid, service, columns, rows, watcher)
    }
}

fun AppModel.openScreen(session: Session, workload: WorkloadItem) = openConsole { scope ->
    PictureSession(getApplication(), workload.name, ::guestKeyboard, scope) { watcher ->
        session.cluster.openScreen(workload.vmid, watcher)
    }.also { it.connect() }
}

fun AppModel.guestKeyboard() = if (preferences.value.hasTurkishGuests) {
    com.whiterve.android.bridge.Keyboard.TURKISH_Q
} else {
    com.whiterve.android.bridge.Keyboard.US
}

/** The best way to look at something: VMs have a screen, and everything else has a shell. */
fun AppModel.openBest(session: Session, workload: WorkloadItem) =
    if (workload.isVm) openScreen(session, workload) else openShell(session, workload)
