package com.whiterve.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.Action
import com.whiterve.android.bridge.Battery
import com.whiterve.android.bridge.BatteryRules
import com.whiterve.android.bridge.BatterySource
import com.whiterve.android.bridge.BatteryState
import com.whiterve.android.bridge.ServerVersion
import com.whiterve.android.bridge.Upkeep
import com.whiterve.android.data.Session
import com.whiterve.android.data.Topic
import com.whiterve.android.ui.theme.WhiteR
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay

/** Which version the host has, and whether there is a newer one. */
@Composable
fun VersionCard(model: AppModel, session: Session) {
    val version = session.version.value
    var isAsking by rememberSaveable { mutableStateOf(false) }
    val check = stringResource(R.string.update_check)
    // The server is gone for a moment meanwhile.
    LaunchedEffect(version?.isInstalling) {
        while (version?.isInstalling == true) {
            delay(5.seconds)
            session.refresh(setOf(Topic.VERSION))
        }
    }
    Card(
        title = stringResource(R.string.update),
        right = {
            Tool(R.drawable.ic_refresh_cw, check, Modifier.slim()) {
                model.run(session, check, Action.Upkeep(Upkeep.CheckVersion(session.host)), setOf(Topic.VERSION))
            }
        },
    ) {
        if (version == null) {
            if (session.version.problem == null) Muted(stringResource(R.string.loading))
            Trouble(session.version.problem)
        } else {
            About(version) { isAsking = true }
        }
        Muted(stringResource(R.string.update_privacy), Modifier.padding(top = 8.dp))
    }
    val latest = version?.latest
    if (isAsking && latest != null) {
        val confirm = rememberConfirmation()
        val title = stringResource(R.string.job_version, latest)
        Question(title, stringResource(R.string.update_install), { isAsking = false }, onConfirm = {
            confirm(title) {
                model.run(session, title, Action.Upkeep(Upkeep.InstallVersion(session.host, latest)), setOf(Topic.VERSION))
                isAsking = false
            }
        }) { Text(stringResource(R.string.update_note)) }
    }
}

@Composable
private fun About(version: ServerVersion, onInstall: () -> Unit) {
    val latest = version.latest
    val open = rememberBrowser()
    val (text, color) = when {
        version.isInstalling -> stringResource(R.string.job_working) to WhiteR.colors.warn
        latest != null -> stringResource(R.string.update_available, latest) to WhiteR.colors.warn
        else -> stringResource(R.string.update_current) to WhiteR.colors.ok
    }
    val checked = version.checkedUtc?.let { stringResource(R.string.update_checked, formatTime(it)) }
    Remark(text, color)
    Muted(listOfNotNull("whiterd ${version.current}", checked).joinToString(" \u00B7 "), Modifier.padding(top = 4.dp))
    Trouble(version.problem)
    if (latest == null) return
    Row(Modifier.padding(top = 8.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        if (version.canInstall) {
            Primary(stringResource(R.string.update_install), icon = R.drawable.ic_download, enabled = !version.isInstalling, onClick = onInstall)
        }
        version.page?.let { page ->
            Secondary(stringResource(R.string.update_news), icon = R.drawable.ic_external_link) { open(page) }
        }
    }
    if (!version.canInstall) Muted(stringResource(R.string.update_by_hand), Modifier.padding(top = 8.dp))
}

@Composable
private fun describe(state: BatteryState): String = listOfNotNull(
    state.model,
    state.chargePct?.let { stringResource(R.string.ups_charged, formatPercent(it.toFloat())) },
    state.minutesLeft?.let { stringResource(R.string.ups_lasts, it.toInt()) },
    state.loadPct?.let { stringResource(R.string.ups_load, formatPercent(it.toFloat())) },
).joinToString(" \u00B7 ")

/** What keeps the host running for a while when the power fails. */
@Composable
fun BatteryCard(model: AppModel, session: Session) {
    var isEditing by rememberSaveable { mutableStateOf(false) }
    var isRemoving by rememberSaveable { mutableStateOf(false) }
    val battery = session.battery.value
    val rules = battery?.rules
    Card(title = stringResource(R.string.ups)) {
        Trouble(session.battery.problem)
        if (battery == null) return@Card
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (rules == null) Muted(stringResource(R.string.ups_long)) else State(battery)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val label = if (rules == null) R.string.set_up else R.string.edit
                Secondary(stringResource(label), icon = R.drawable.ic_plug) { isEditing = true }
                if (rules != null) Secondary(stringResource(R.string.remove), icon = R.drawable.ic_trash_2) { isRemoving = true }
            }
        }
    }
    if (isEditing) BatteryQuestion(model, session, rules) { isEditing = false }
    if (isRemoving) {
        val title = "${stringResource(R.string.remove)}: ${stringResource(R.string.ups)}"
        Question(title, stringResource(R.string.remove), { isRemoving = false }, isDangerous = true, onConfirm = {
            model.run(session, title, Action.Upkeep(Upkeep.DeleteBattery(session.host)), setOf(Topic.BATTERY))
            isRemoving = false
        }) { Text(stringResource(R.string.ups_remove_note)) }
    }
}

@Composable
private fun State(battery: Battery) = Column {
    val state = battery.state
    val (text, color) = when {
        state == null -> R.string.ups_silent to WhiteR.colors.err
        state.onBattery -> R.string.ups_battery to WhiteR.colors.err
        state.needsReplacement -> R.string.ups_replace to WhiteR.colors.warn
        else -> R.string.ups_mains to WhiteR.colors.ok
    }
    Condition(stringResource(text), color)
    state?.let { Muted(describe(it), Modifier.padding(top = 4.dp)) }
    Trouble(battery.problem)
}

/** Drivers of Network UPS Tools for devices with a USB cable. */
private val DRIVERS = listOf(
    "usbhid-ups", "nutdrv_qx", "blazer_usb", "bcmxcp_usb", "richcomm_usb", "riello_usb", "tripplite_usb", "nutdrv_atcl_usb",
)

/** What someone has filled in about the battery, `null` if something is wrong. */
fun batteryRules(source: BatterySource, charge: String, minutes: String, cuts: Boolean): BatteryRules? {
    val least = charge.trim().toUByteOrNull()?.takeIf { it in 1u..99u } ?: return null
    val after = if (minutes.isBlank()) null else minutes.trim().toUIntOrNull()?.takeIf { it > 0u } ?: return null
    if (source is BatterySource.Server && (source.address.isBlank() || source.name.isBlank())) return null
    return BatteryRules(source, after, least, cuts && source is BatterySource.Usb)
}

@Composable
private fun BatteryQuestion(model: AppModel, session: Session, known: BatteryRules?, onClose: () -> Unit) {
    val source = known?.source
    val server = source as? BatterySource.Server
    var isRemote by rememberSaveable { mutableStateOf(server != null) }
    var driver by rememberSaveable { mutableStateOf((source as? BatterySource.Usb)?.driver ?: DRIVERS.first()) }
    var address by rememberSaveable { mutableStateOf(server?.address.orEmpty()) }
    var name by rememberSaveable { mutableStateOf(server?.name ?: "ups") }
    var charge by rememberSaveable { mutableStateOf((known?.minChargePct ?: 30u).toString()) }
    var minutes by rememberSaveable { mutableStateOf(known?.afterMinutes?.toString().orEmpty()) }
    var cuts by rememberSaveable { mutableStateOf(known?.cutOutlets ?: false) }
    val chosen = if (isRemote) BatterySource.Server(address.trim(), name.trim()) else BatterySource.Usb(driver)
    val rules = batteryRules(chosen, charge, minutes, cuts)
    val confirm = rememberConfirmation()
    val job = stringResource(R.string.job_ups)
    Question(stringResource(R.string.ups), stringResource(R.string.save), onClose, canConfirm = rules != null, onConfirm = {
        if (rules != null) {
            confirm(job) {
                model.run(session, job, Action.Upkeep(Upkeep.SaveBattery(session.host, rules)), setOf(Topic.BATTERY))
                onClose()
            }
        }
    }) {
        Muted(stringResource(R.string.ups_note))
        Label(stringResource(R.string.ups_where))
        Segments(
            listOf(false to stringResource(R.string.ups_usb), true to stringResource(R.string.ups_server)),
            isRemote,
        ) { isRemote = it }
        if (isRemote) {
            Field(
                stringResource(R.string.ups_address),
                address,
                hint = stringResource(R.string.ups_address_hint),
                placeholder = "192.168.1.5",
                keyboard = KeyboardType.Uri,
            ) { address = it }
            Field(stringResource(R.string.ups_name), name, hint = stringResource(R.string.ups_name_hint)) { name = it }
        } else {
            Chooser(
                stringResource(R.string.ups_driver),
                (DRIVERS + driver).distinct().map { it to it },
                driver,
                hint = stringResource(R.string.ups_driver_hint),
            ) { driver = it }
        }
        Field(
            stringResource(R.string.ups_charge),
            charge,
            hint = stringResource(R.string.ups_charge_hint),
            keyboard = KeyboardType.Number,
        ) { charge = it }
        Field(
            stringResource(R.string.ups_minutes),
            minutes,
            hint = stringResource(R.string.ups_minutes_hint),
            keyboard = KeyboardType.Number,
            isLast = true,
        ) { minutes = it }
        if (!isRemote) Toggle(stringResource(R.string.ups_cut), cuts, hint = stringResource(R.string.ups_cut_hint)) { cuts = it }
    }
}
