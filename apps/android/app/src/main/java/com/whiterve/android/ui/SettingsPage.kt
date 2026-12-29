package com.whiterve.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatDelegate
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.core.os.LocaleListCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.withResumed
import com.whiterve.android.AppModel
import com.whiterve.android.BuildConfig
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.AlertItem
import com.whiterve.android.bridge.BrowserLogin
import com.whiterve.android.bridge.Metric
import com.whiterve.android.bridge.Upkeep
import com.whiterve.android.data.Accent
import com.whiterve.android.data.Session
import com.whiterve.android.data.ThemeMode
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR
import com.whiterve.android.ui.theme.accentStops
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

private val topics = setOf(Topic.ALERTS, Topic.WORKLOADS, Topic.PROVIDER, Topic.CONNECTED)

@Composable
fun SettingsPage(model: AppModel, session: Session, onBack: () -> Unit) = Refreshed(
    session,
    if (session.isAdmin) topics + Topic.MAIL else topics,
) {
    item(key = "head") { SubpageHead(stringResource(R.string.tab_settings), null, onBack) }
    item(key = "account") { AccountCard(model, session) }
    item(key = "appearance") { AppearanceCard(model) }
    item(key = "security") { SecurityCard(model, session) }
    item(key = "notices") { NoticesCard(model, session) }
    if (session.isAdmin) item(key = "mail") { MailCard(model, session) }
    item(key = "keyboard") { KeyboardCard(model) }
    item(key = "alerts") { AlertsCard(model, session) }
    if (session.isAdmin) item(key = "config") { ConfigCard(model, session) }
    item(key = "about") { About() }
}

@Composable
private fun About() = Row(verticalAlignment = Alignment.CenterVertically) {
    var isOpen by rememberSaveable { mutableStateOf(false) }
    Muted(stringResource(R.string.version, BuildConfig.VERSION_NAME), Modifier.weight(1f))
    TextButton({ isOpen = true }) { Text(stringResource(R.string.licenses), color = WhiteR.colors.secondary) }
    if (isOpen) {
        val resources = LocalResources.current
        val text = remember { resources.openRawResource(R.raw.licenses).bufferedReader().use { it.readText() } }
        AlertDialog(
            onDismissRequest = { isOpen = false },
            confirmButton = { TextButton({ isOpen = false }) { Text(stringResource(R.string.close), color = WhiteR.colors.text) } },
            title = { Text(stringResource(R.string.licenses)) },
            text = { Text(text, Modifier.verticalScroll(rememberScrollState()), style = MaterialTheme.typography.bodySmall) },
            containerColor = WhiteR.colors.surface,
        )
    }
}

@Composable
private fun AccountCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.account)) {
    val preferences by model.preferences.collectAsStateWithLifecycle()
    var isChanging by rememberSaveable { mutableStateOf(false) }
    Entry(session.saved.username, detail = stringResource(session.saved.role.label), left = { Sign(R.drawable.ic_user) })
    Line()
    Entry(session.saved.name, detail = session.cluster.address(), left = { Sign(R.drawable.ic_server) })
    Secondary(stringResource(R.string.change_password), icon = R.drawable.ic_key_round) { isChanging = !isChanging }
    if (isChanging) Box(Modifier.padding(top = 12.dp)) { PasswordForm(model, session) }
    ConnectionEntry(model, session)
    val others = preferences.clusters.filter { it.name != session.saved.name }
    Text(stringResource(R.string.clusters), Modifier.padding(top = 16.dp, bottom = 4.dp), style = MaterialTheme.typography.titleSmall)
    others.forEach { other ->
        Entry(other.name, detail = other.addresses.firstOrNull(), left = { Sign(R.drawable.ic_server) }) {
            Tool(R.drawable.ic_trash_2, "${stringResource(R.string.cluster_forget)}: ${other.name}") { model.forget(other.name) }
            Tool(R.drawable.ic_chevron_right, "${stringResource(R.string.connect)}: ${other.name}") { model.switchTo(other.name) }
        }
    }
    Secondary(stringResource(R.string.cluster_new), icon = R.drawable.ic_plus, onClick = model::addCluster)
}

/** Account of somebody else, such as Google, that lets this user in as well. */
@Composable
private fun ConnectionEntry(model: AppModel, session: Session) {
    val provider = session.provider.value?.ifEmpty { null } ?: return
    val connected = session.connected.value?.filter { it.username == session.saved.username } ?: return
    val scope = rememberCoroutineScope()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    var attempt by remember { mutableStateOf<BrowserLogin?>(null) }
    var waiting by remember { mutableStateOf<Job?>(null) }
    var problem by remember { mutableStateOf<String?>(null) }
    val job = "${stringResource(R.string.sso_disconnect)}: $provider"
    val stop = {
        waiting?.cancel()
        attempt = null
    }
    if (connected.isEmpty()) {
        Entry(provider, detail = stringResource(R.string.sso_connect_note), left = { Sign(R.drawable.ic_link) }) {
            Secondary(stringResource(R.string.sso_connect)) {
                problem = null
                waiting = scope.launch {
                    session.ask({
                        val begun = session.cluster.beginConnection()
                        attempt = begun
                        begun.finish()
                    }) { problem = it }
                    attempt = null
                    lifecycle.withResumed {}
                    session.refresh(setOf(Topic.CONNECTED))
                }
            }
        }
    }
    var leaving by remember { mutableStateOf<String?>(null) }
    connected.forEach { account ->
        Entry(provider, detail = account.email ?: stringResource(R.string.sso_connected), left = { Sign(R.drawable.ic_link) }) {
            Tool(R.drawable.ic_trash_2, job) { leaving = account.id }
        }
    }
    leaving?.let { id ->
        Question(job, stringResource(R.string.sso_disconnect), { leaving = null }, isDangerous = true, onConfirm = {
            model.run(session, job, Action.Upkeep(Upkeep.Disconnect(id)), setOf(Topic.CONNECTED))
            leaving = null
        }) { Text(stringResource(R.string.sso_disconnect_note)) }
    }
    Trouble(problem)
    attempt?.let { BrowserQuestion(it.url(), it.code(), stop) }
}

@Composable
private fun AppearanceCard(model: AppModel) = Card(title = stringResource(R.string.appearance)) {
    val preferences by model.preferences.collectAsStateWithLifecycle()
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Label(stringResource(R.string.theme))
        Segments(
            listOf(
                ThemeMode.DARK to stringResource(R.string.theme_dark),
                ThemeMode.LIGHT to stringResource(R.string.theme_light),
                ThemeMode.SYSTEM to stringResource(R.string.theme_system),
            ),
            preferences.theme,
        ) { mode -> model.change { it.copy(theme = mode) } }
        Label("${stringResource(R.string.accent)}: ${name(preferences.accent)}")
        Row(Modifier.fillMaxWidth().selectableGroup(), Arrangement.SpaceBetween) {
            Accent.entries.forEach { Swatch(it, it == preferences.accent) { model.change { all -> all.copy(accent = it) } } }
        }
        Label(stringResource(R.string.language))
        val language = LocalConfiguration.current.locales[0].language
        Segments(listOf("tr" to "T\u00FCrk\u00E7e", "en" to "English"), if (language == "tr") "tr" else "en") {
            AppCompatDelegate.setApplicationLocales(LocaleListCompat.forLanguageTags(it))
        }
    }
}


@Composable
private fun name(accent: Accent) = stringResource(
    when (accent) {
        Accent.PLATINUM -> R.string.accent_platinum
        Accent.SILVER -> R.string.accent_silver
        Accent.ICE_BLUE -> R.string.accent_ice_blue
        Accent.EMERALD -> R.string.accent_emerald
        Accent.VIOLET -> R.string.accent_violet
        Accent.AMBER -> R.string.accent_amber
        Accent.CRIMSON -> R.string.accent_crimson
    },
)

@Composable
private fun Swatch(accent: Accent, isChosen: Boolean, onChoose: () -> Unit) {
    val name = name(accent)
    Box(
        Modifier
            .size(44.dp)
            .clip(CircleShape)
            .border(2.dp, if (isChosen) WhiteR.colors.text else WhiteR.colors.border, CircleShape)
            .selectable(isChosen, role = Role.RadioButton, onClick = onChoose)
            .semantics { contentDescription = name }
            .padding(6.dp)
            .clip(CircleShape)
            .background(Brush.verticalGradient(accentStops(accent, WhiteR.colors.isDark))),
    )
}

@Composable
private fun SecurityCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.security)) {
    val preferences by model.preferences.collectAsStateWithLifecycle()
    val guard = LocalGuard.current
    val isSaved = model.vault.has(session.saved.name)
    val hint = when {
        !guard.canLock -> R.string.biometric_missing
        !isSaved -> R.string.biometric_not_saved
        else -> R.string.biometric_lock_hint
    }
    Toggle(
        stringResource(R.string.biometric_lock),
        preferences.isLocked,
        hint = stringResource(hint),
        enabled = guard.canLock && isSaved,
    ) { model.setLocked(session, it, guard) }
}

@Composable
private fun KeyboardCard(model: AppModel) = Card(title = stringResource(R.string.guest_keyboard)) {
    val preferences by model.preferences.collectAsStateWithLifecycle()
    Segments(
        listOf(false to stringResource(R.string.keyboard_us), true to stringResource(R.string.keyboard_turkish)),
        preferences.hasTurkishGuests,
    ) { isTurkish -> model.change { it.copy(hasTurkishGuests = isTurkish) } }
    Muted(stringResource(R.string.guest_keyboard_hint), Modifier.padding(top = 8.dp))
}

@Composable
private fun name(metric: Metric) = stringResource(
    when (metric) {
        Metric.CPU -> R.string.metric_cpu
        Metric.STORAGE -> R.string.metric_storage
        Metric.TEMPERATURE -> R.string.metric_temperature
    },
)

@Composable
private fun AlertsCard(model: AppModel, session: Session) {
    var isAdding by rememberSaveable { mutableStateOf(false) }
    Card(
        title = stringResource(R.string.alert_rules),
        right = {
            if (session.canOperate) Tool(R.drawable.ic_plus, stringResource(R.string.alert_add), Modifier.slim()) { isAdding = true }
        },
    ) {
        Trouble(session.alerts.problem)
        if (session.alerts.value?.isEmpty() == true) Muted(stringResource(R.string.alert_rules_empty))
        session.alerts.value.orEmpty().forEachIndexed { index, rule ->
            if (index > 0) Line()
            AlertEntry(model, session, rule)
        }
    }
    if (isAdding) AlertQuestion(model, session) { isAdding = false }
}

@Composable
private fun AlertEntry(model: AppModel, session: Session, rule: AlertItem) {
    val job = stringResource(R.string.job_alert)
    val limit = if (rule.metric == Metric.TEMPERATURE) "> ${rule.threshold.toInt()} \u00B0C" else "> ${formatPercent(rule.threshold)}"
    Entry(
        name(rule.metric),
        detail = "${stringResource(R.string.alert_for, limit, rule.durationSecs.toInt())}, ${rule.project}",
        left = { Dot(if (rule.enabled) WhiteR.colors.ok else WhiteR.colors.muted) },
    ) {
        if (session.canOperate) {
            Tool(R.drawable.ic_trash_2, "${stringResource(R.string.delete)}: ${name(rule.metric)}") {
                model.run(session, job, Action.DeleteAlert(rule.id), setOf(Topic.ALERTS))
            }
        }
    }
}

@Composable
private fun AlertQuestion(model: AppModel, session: Session, onClose: () -> Unit) {
    val projects = session.projects
    var metric by rememberSaveable { mutableStateOf(Metric.CPU) }
    var threshold by rememberSaveable { mutableStateOf("85") }
    var duration by rememberSaveable { mutableStateOf("300") }
    var project by rememberSaveable { mutableStateOf(projects.singleOrNull()) }
    val limit = threshold.replace(',', '.').toFloatOrNull()
    val seconds = duration.toUIntOrNull()
    val job = stringResource(R.string.job_alert)
    val number = stringResource(R.string.field_number)
    Question(
        stringResource(R.string.alert_add),
        stringResource(R.string.save),
        onClose,
        canConfirm = limit != null && seconds != null && project != null,
        onConfirm = {
            val chosen = project
            if (limit != null && seconds != null && chosen != null) {
                model.run(session, job, Action.AddAlert(chosen, metric, limit, seconds), setOf(Topic.ALERTS))
                onClose()
            }
        },
    ) {
        Chooser(stringResource(R.string.alert_metric), Metric.entries.map { it to name(it) }, metric) { metric = it }
        Field(
            stringResource(R.string.alert_threshold),
            threshold,
            problem = number.takeIf { limit == null },
            keyboard = KeyboardType.Decimal,
        ) { threshold = it }
        Field(
            stringResource(R.string.alert_duration),
            duration,
            problem = number.takeIf { seconds == null },
            keyboard = KeyboardType.Number,
        ) { duration = it }
        Chooser(stringResource(R.string.project), projects.map { it to it }, project) { project = it }
    }
}

@Composable
private fun ConfigCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.config_backup)) {
    var passphrase by remember { mutableStateOf("") }
    var isBusy by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    var isDone by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val failed = stringResource(R.string.config_backup_failed)
    val confirm = rememberConfirmation()
    val title = stringResource(R.string.config_backup)
    val choose = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { file ->
        if (file == null) return@rememberLauncherForActivityResult
        isBusy = true
        problem = null
        scope.launch {
            session.ask({
                isDone = model.write(file, session.cluster.saveHostConfig(null, passphrase))
                if (isDone) passphrase = "" else problem = failed
            }) { problem = it }
            isBusy = false
        }
    }
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Muted(stringResource(R.string.config_backup_note))
        Field(
            stringResource(R.string.passphrase),
            passphrase,
            hint = stringResource(R.string.passphrase_short),
            keyboard = KeyboardType.Password,
            isLast = true,
        ) {
            passphrase = it
            // It is also emptied after it has been used.
            if (it.isNotEmpty()) isDone = false
        }
        Trouble(problem)
        if (isDone) {
            Remark(stringResource(R.string.config_backup_done), WhiteR.colors.ok)
        }
        Secondary(stringResource(R.string.save), icon = R.drawable.ic_download, enabled = !isBusy && passphrase.length >= 12) {
            confirm(title) { choose.launch("${session.hosts.firstOrNull()?.name ?: "whiter"}-config.wrc") }
        }
    }
}
