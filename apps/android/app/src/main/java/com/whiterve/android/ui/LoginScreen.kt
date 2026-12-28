package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.withResumed
import com.whiterve.android.AppModel
import com.whiterve.android.Phase
import com.whiterve.android.R
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.BrowserLogin
import com.whiterve.android.bridge.Role
import com.whiterve.android.bridge.parseAddresses
import com.whiterve.android.data.SavedCluster
import com.whiterve.android.data.Session
import com.whiterve.android.data.explain
import com.whiterve.android.ui.theme.Mono
import com.whiterve.android.ui.theme.WhiteR
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** The logo, and a column that also fits on a tablet. */
@Composable
private fun Welcome(content: @Composable ColumnScope.() -> Unit) = Box(Modifier.fillMaxSize().safeDrawingPadding().imePadding()) {
    Column(
        Modifier
            .align(Alignment.Center)
            .widthIn(max = 440.dp)
            .verticalScroll(rememberScrollState())
            .padding(20.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Box(Modifier.fillMaxWidth().padding(vertical = 16.dp), contentAlignment = Alignment.Center) { Lockup(56.dp, 27.dp) }
        content()
    }
}

@Composable
fun LoginScreen(model: AppModel) {
    val preferences by model.preferences.collectAsStateWithLifecycle()
    val known = preferences.cluster
    // Not everything is kept while the phone turns: a password never leaves the memory.
    var name by rememberSaveable(known?.name) { mutableStateOf(known?.name.orEmpty()) }
    var addresses by rememberSaveable(known?.name) { mutableStateOf(known?.addresses?.joinToString(", ").orEmpty()) }
    var username by rememberSaveable(known?.name) { mutableStateOf(known?.username.orEmpty()) }
    var password by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }
    var remember by rememberSaveable { mutableStateOf(true) }
    var tunnel by remember(known?.name) { mutableStateOf(known?.let { model.vault.tunnel(it.name) }) }
    var isBusy by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    var isChecked by remember { mutableStateOf(false) }
    var isBrowser by remember { mutableStateOf(false) }
    var seen by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val guard = LocalGuard.current

    val lifecycle = LocalLifecycleOwner.current.lifecycle
    var browser by remember { mutableStateOf<BrowserLogin?>(null) }
    var waiting by remember { mutableStateOf<Job?>(null) }

    fun attempt(certificate: String?, withBrowser: Boolean) {
        isChecked = true
        isBrowser = withBrowser
        val all = parseAddresses(addresses)
        if (all.isEmpty() || !withBrowser && (username.isBlank() || password.isEmpty())) return
        val cluster = SavedCluster(
            name = name.trim().ifEmpty { all.first().substringAfter("://").substringBefore(':') },
            addresses = all,
            certificate = certificate,
            username = username.trim(),
            role = Role.READ_ONLY,
            projects = emptyList(),
        )
        isBusy = true
        problem = null
        waiting = scope.launch {
            try {
                if (withBrowser) {
                    val begun = model.beginBrowserLogin(cluster, tunnel)
                    browser = begun
                    val login = begun.finish() ?: return@launch
                    // Nobody can show a fingerprint while the browser covers the app.
                    lifecycle.withResumed {}
                    browser = null
                    model.enter(cluster, tunnel, login, remember, guard)
                    return@launch
                }
                model.logIn(cluster, tunnel, password, code.trim().ifEmpty { null }, remember, guard)
            } catch (unknown: BridgeException.UnknownCertificate) {
                seen = unknown.fingerprint
            } catch (other: BridgeException) {
                problem = context.explain(other)
            } finally {
                browser = null
                isBusy = false
            }
        }
    }

    Welcome {
        model.notice?.let { Text(stringResource(it), color = WhiteR.colors.warn, style = MaterialTheme.typography.bodyMedium) }
        val only = preferences.clusters.singleOrNull()
        if (only != null && known == null) {
            Secondary(only.name, Modifier.fillMaxWidth(), R.drawable.ic_server) { model.switchTo(only.name) }
        } else if (preferences.clusters.size > 1) {
            Segments(preferences.clusters.map { it.name to it.name }, known?.name) { model.switchTo(it) }
        }
        val missing = stringResource(R.string.field_required)
        Card {
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Field(
                    stringResource(R.string.cluster_addresses),
                    addresses,
                    hint = stringResource(R.string.cluster_addresses_hint),
                    problem = missing.takeIf { isChecked && addresses.isBlank() },
                    placeholder = "10.0.0.10",
                    keyboard = KeyboardType.Uri,
                ) { addresses = it }
                Field(
                    stringResource(R.string.cluster_name),
                    name,
                    placeholder = stringResource(R.string.optional),
                ) { name = it }
                Field(
                    stringResource(R.string.username),
                    username,
                    problem = missing.takeIf { isChecked && !isBrowser && username.isBlank() },
                ) { username = it }
                Field(
                    stringResource(R.string.password),
                    password,
                    problem = missing.takeIf { isChecked && !isBrowser && password.isEmpty() },
                    keyboard = KeyboardType.Password,
                ) { password = it }
                Field(
                    stringResource(R.string.login_code),
                    code,
                    hint = stringResource(R.string.login_code_hint),
                    keyboard = KeyboardType.Number,
                    isLast = true,
                ) { code = it }
                Toggle(
                    stringResource(R.string.login_remember),
                    remember,
                    hint = stringResource(R.string.login_remember_hint),
                ) { remember = it }
                TunnelChoice(tunnel) { tunnel = it }
            }
        }
        problem?.let { Text(it, color = WhiteR.colors.err, style = MaterialTheme.typography.bodyMedium) }
        // A certificate that was accepted belongs to its addresses.
        val certificate = { known?.certificate?.takeIf { parseAddresses(addresses) == known.addresses } }
        Primary(
            stringResource(if (isBusy) R.string.login_busy else R.string.log_in),
            Modifier.fillMaxWidth(),
            enabled = !isBusy,
        ) { attempt(certificate(), withBrowser = false) }
        Secondary(stringResource(R.string.sso), Modifier.fillMaxWidth(), R.drawable.ic_globe, enabled = !isBusy) {
            attempt(certificate(), withBrowser = true)
        }
        if (known != null) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.Center) {
                TextButton(model::addCluster) { Text(stringResource(R.string.cluster_new), color = WhiteR.colors.secondary) }
                TextButton({ model.forget(known.name) }) {
                    Text(stringResource(R.string.cluster_forget), color = WhiteR.colors.muted)
                }
            }
        }
    }
    seen?.let { fingerprint ->
        CertificateQuestion(fingerprint, stringResource(R.string.certificate_compare), { seen = null }) {
            seen = null
            attempt(fingerprint, isBrowser)
        }
    }
    browser?.let { BrowserQuestion(it.url(), it.code()) { waiting?.cancel() } }
}

@Composable
fun CertificateQuestion(fingerprint: String, about: String, onClose: () -> Unit, onTrust: () -> Unit) = Question(
    stringResource(R.string.certificate_unknown),
    stringResource(R.string.certificate_trust),
    onClose,
    onConfirm = onTrust,
) {
    Text(about, style = MaterialTheme.typography.bodyMedium)
    val pairs = if (':' in fingerprint) fingerprint.split(':') else fingerprint.chunked(2)
    val lines = pairs.chunked(8).joinToString("\n") { it.joinToString(":").uppercase() }
    SelectionContainer {
        Text(lines, color = WhiteR.colors.text, style = TextStyle(fontFamily = Mono, fontSize = 13.sp, lineHeight = 20.sp))
    }
}

@Composable
fun LockedScreen(model: AppModel, cluster: SavedCluster) {
    val guard = LocalGuard.current
    LaunchedEffect(cluster) { model.unlock(cluster, guard) }
    Welcome {
        Column(
            Modifier.fillMaxWidth(),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(cluster.name, style = MaterialTheme.typography.titleLarge)
            Muted(stringResource(R.string.unlock_about))
            Primary(stringResource(R.string.unlock), icon = R.drawable.ic_lock_open) { model.unlock(cluster, guard) }
            TextButton(model::logOut) { Text(stringResource(R.string.unlock_other), color = WhiteR.colors.muted) }
        }
    }
}

@Composable
fun UnreachableScreen(model: AppModel, phase: Phase.Unreachable) = Welcome {
    Text(phase.cluster.name, style = MaterialTheme.typography.titleLarge)
    Trouble(phase.reason)
    Primary(stringResource(R.string.retry), Modifier.fillMaxWidth(), R.drawable.ic_refresh_cw, onClick = model::start)
    TextButton(model::logOut, Modifier.fillMaxWidth()) { Text(stringResource(R.string.log_out), color = WhiteR.colors.muted) }
}

/** Accounts that someone else has set up need a password of their own first. */
@Composable
fun PasswordScreen(model: AppModel, session: Session) = Welcome {
    Text(stringResource(R.string.password_must_change), style = MaterialTheme.typography.bodyMedium)
    PasswordForm(model, session)
    TextButton(model::logOut, Modifier.fillMaxWidth()) { Text(stringResource(R.string.log_out), color = WhiteR.colors.muted) }
}

@Composable
fun PasswordForm(model: AppModel, session: Session) {
    var old by remember { mutableStateOf("") }
    var new by remember { mutableStateOf("") }
    var again by remember { mutableStateOf("") }
    var isBusy by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val isShort = new.length < 8
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Field(stringResource(R.string.password_old), old, keyboard = KeyboardType.Password) { old = it }
        Field(
            stringResource(R.string.password_new),
            new,
            hint = stringResource(R.string.password_short),
            keyboard = KeyboardType.Password,
        ) { new = it }
        Field(
            stringResource(R.string.password_again),
            again,
            problem = stringResource(R.string.password_differs).takeIf { again.isNotEmpty() && again != new },
            keyboard = KeyboardType.Password,
            isLast = true,
        ) { again = it }
        Trouble(problem)
        Muted(stringResource(R.string.password_note))
        Primary(
            stringResource(R.string.change_password),
            Modifier.fillMaxWidth(),
            enabled = !isBusy && old.isNotEmpty() && !isShort && again == new,
        ) {
            isBusy = true
            scope.launch {
                problem = model.changePassword(session, old, new)
                isBusy = false
            }
        }
    }
}
