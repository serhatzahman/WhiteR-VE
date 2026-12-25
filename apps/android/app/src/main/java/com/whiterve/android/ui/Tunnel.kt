package com.whiterve.android.ui

import android.net.Uri
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.TunnelItem
import com.whiterve.android.bridge.checkTunnel
import com.whiterve.android.data.Session
import com.whiterve.android.data.explain
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** Configurations are a few lines long. */
private const val MAX_CONFIGURATION = 64 * 1024

/** Whether the cluster is reached through WireGuard, which is part of this app. */
@Composable
fun TunnelChoice(tunnel: String?, onChange: (String?) -> Unit) {
    var isAsking by rememberSaveable { mutableStateOf(false) }
    if (tunnel == null) {
        Secondary(stringResource(R.string.tunnel_add), icon = R.drawable.ic_shield) { isAsking = true }
    } else {
        Entry(
            stringResource(R.string.tunnel_used),
            detail = stringResource(R.string.tunnel_used_hint),
            left = { Picture(R.drawable.ic_shield_check) },
        ) { Tool(R.drawable.ic_trash_2, stringResource(R.string.tunnel_remove)) { onChange(null) } }
    }
    if (isAsking) {
        ConfigurationQuestion({ isAsking = false }) {
            onChange(it)
            isAsking = false
        }
    }
}

@Composable
private fun ConfigurationQuestion(onClose: () -> Unit, onUse: (String) -> Unit) {
    // It contains a private key, so it is not saved while the phone turns.
    var text by remember { mutableStateOf("") }
    var problem by remember { mutableStateOf<String?>(null) }
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val choose = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { file: Uri? ->
        if (file == null) return@rememberLauncherForActivityResult
        scope.launch {
            try {
                text = withContext(Dispatchers.IO) {
                    val content = context.contentResolver.openInputStream(file)
                    content?.use { String(it.readNBytesUpTo(MAX_CONFIGURATION)) }.orEmpty()
                }
                problem = null
            } catch (broken: IOException) {
                problem = broken.localizedMessage
            }
        }
    }
    Question(
        stringResource(R.string.tunnel_add),
        stringResource(R.string.tunnel_use),
        onClose,
        canConfirm = text.isNotBlank(),
        onConfirm = {
            try {
                checkTunnel(text)
                onUse(text.trim())
            } catch (wrong: BridgeException) {
                problem = context.explain(wrong)
            }
        },
    ) {
        Muted(stringResource(R.string.tunnel_about))
        Field(
            stringResource(R.string.tunnel_config),
            text,
            hint = stringResource(R.string.tunnel_config_hint),
            problem = problem,
            lines = 5,
        ) {
            text = it
            problem = null
        }
        // Providers do not agree on what kind of file it is.
        Secondary(stringResource(R.string.tunnel_file)) { choose.launch(arrayOf("*/*")) }
    }
}

private fun java.io.InputStream.readNBytesUpTo(limit: Int): ByteArray {
    val content = ByteArray(limit)
    var length = 0
    while (length < limit) {
        val count = read(content, length, limit - length)
        if (count < 0) break
        length += count
    }
    return content.copyOf(length)
}

/** Lets this phone into a tunnel of the host that is connected. */
@Composable
fun JoinTunnelQuestion(model: AppModel, session: Session, tunnel: TunnelItem, onClose: () -> Unit) {
    var address by rememberSaveable { mutableStateOf("") }
    var device by rememberSaveable { mutableStateOf(Build.MODEL.orEmpty()) }
    val title = stringResource(R.string.job_tunnel_join, tunnel.name)
    // A certificate of an authority is only valid for the name of the cluster.
    val isPossible = session.saved.certificate != null || session.cluster.address().startsWith("http:")
    Question(
        title,
        stringResource(R.string.connect),
        onClose,
        canConfirm = isPossible && address.isNotBlank() && device.isNotBlank(),
        onConfirm = {
            model.joinTunnel(session, title, tunnel.name, device.trim(), address.trim())
            onClose()
        },
    ) {
        if (!isPossible) {
            Trouble(stringResource(R.string.tunnel_certificate))
            return@Question
        }
        Text(stringResource(R.string.tunnel_join_about, tunnel.address), style = MaterialTheme.typography.bodyMedium)
        Field(
            stringResource(R.string.tunnel_public),
            address,
            hint = stringResource(R.string.tunnel_public_hint, tunnel.port.toInt()),
            placeholder = "home.example.com",
            keyboard = KeyboardType.Uri,
        ) { address = it }
        Field(stringResource(R.string.tunnel_device), device, isLast = true) { device = it }
    }
}
