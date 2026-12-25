package com.whiterve.android.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Cluster
import com.whiterve.android.bridge.RemoteDesktop
import com.whiterve.android.bridge.WorkloadItem
import com.whiterve.android.data.SavedDesktop
import com.whiterve.android.data.Session
import com.whiterve.android.ui.console.PictureSession
import kotlin.math.roundToInt

private const val RDP_PORT = 3389

/** Asks how to log in to the desktop of a guest. The password is never kept. */
@Composable
fun DesktopQuestion(model: AppModel, session: Session, workload: WorkloadItem, onClose: () -> Unit) {
    val preferences by model.preferences.collectAsStateWithLifecycle()
    // Names in the tailnet are encrypted on the way, and stay the same.
    val address = workload.tailnetName ?: workload.address.orEmpty()
    val known = preferences.desktops.find { it.workload == workload.id }
    var host by rememberSaveable { mutableStateOf(known?.host ?: address) }
    var port by rememberSaveable { mutableStateOf((known?.port ?: RDP_PORT).toString()) }
    var username by rememberSaveable { mutableStateOf(known?.username ?: "Administrator") }
    var password by remember { mutableStateOf("") }
    var domain by rememberSaveable { mutableStateOf(known?.domain.orEmpty()) }
    val number = port.toIntOrNull()?.takeIf { it in 1..65535 }
    val screen = LocalResources.current.displayMetrics
    Question(
        stringResource(R.string.remote_desktop),
        stringResource(R.string.connect),
        onClose,
        canConfirm = host.isNotBlank() && number != null && username.isNotBlank() && password.isNotEmpty(),
        onConfirm = {
            val saved = SavedDesktop(
                workload.id,
                host.trim(),
                number ?: RDP_PORT,
                username.trim(),
                domain.trim().ifEmpty { null },
                preferences.certificate(host.trim(), number ?: RDP_PORT),
            )
            model.change { it.with(saved) }
            onClose()
            model.openDesktop(session.cluster, workload.name, saved, password, desktopSize(screen.widthPixels, screen.heightPixels, screen.density))
        },
    ) {
        Muted(stringResource(R.string.remote_desktop_hint))
        Field(stringResource(R.string.address), host, keyboard = KeyboardType.Uri) { host = it }
        Field(
            stringResource(R.string.port),
            port,
            problem = stringResource(R.string.field_number).takeIf { number == null },
            keyboard = KeyboardType.Number,
        ) { port = it }
        Field(stringResource(R.string.username), username) { username = it }
        Field(stringResource(R.string.password), password, keyboard = KeyboardType.Password) { password = it }
        Field(stringResource(R.string.domain), domain, placeholder = stringResource(R.string.optional), isLast = true) { domain = it }
    }
}

/**
 * As wide as the phone when it lies on its side, and large enough for the windows of the guest.
 * Guests only take even sizes.
 */
fun desktopSize(width: Int, height: Int, density: Float): Pair<Int, Int> {
    val (long, short) = maxOf(width, height) to minOf(width, height)
    val lines = (short / density * 1.6f).coerceIn(720f, 1080f)
    val columns = lines * long / short
    return (columns.roundToInt() / 4 * 4).coerceIn(1024, 2560) to lines.roundToInt() / 2 * 2
}

fun AppModel.openDesktop(
    cluster: Cluster,
    name: String,
    desktop: SavedDesktop,
    password: String,
    size: Pair<Int, Int>,
) = openConsole { scope ->
    PictureSession(getApplication(), name, ::guestKeyboard, scope) {
        cluster.openDesktop(
            RemoteDesktop(
                host = desktop.host,
                port = desktop.port.toUShort(),
                username = desktop.username,
                password = password,
                domain = desktop.domain,
                width = size.first.toUShort(),
                height = size.second.toUShort(),
                // Someone may have accepted it a moment ago.
                certificate = preferences.value.certificate(desktop.host, desktop.port),
            ),
        )
    }.also { session ->
        session.onTrust = { fingerprint ->
            change { it.with(desktop.copy(certificate = fingerprint)) }
        }
        session.connect()
    }
}
