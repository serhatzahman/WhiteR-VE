package com.whiterve.android.ui

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.padding
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.core.app.NotificationManagerCompat
import androidx.core.net.toUri
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.data.NoticeMode
import com.whiterve.android.data.Session
import kotlinx.coroutines.launch

private data class Permissions(val canNotify: Boolean, val canListen: Boolean) {
    constructor(context: Context) : this(
        NotificationManagerCompat.from(context).areNotificationsEnabled(),
        context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName),
    )
}

/** Whether and how this phone tells about problems of the cluster. */
@Composable
fun NoticesCard(model: AppModel, session: Session) = Card(title = stringResource(R.string.notices)) {
    val preferences by model.preferences.collectAsStateWithLifecycle()
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var problem by remember { mutableStateOf<String?>(null) }
    var permissions by remember { mutableStateOf(Permissions(context)) }
    // Someone may have changed them in the settings of the phone.
    LifecycleResumeEffect(Unit) {
        permissions = Permissions(context)
        onPauseOrDispose {}
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { permissions = Permissions(context) }
    val mode = preferences.notices(session.saved.name)
    Segments(
        listOf(
            NoticeMode.OFF to stringResource(R.string.notices_off),
            NoticeMode.SOMETIMES to stringResource(R.string.notices_sometimes),
            NoticeMode.ALWAYS to stringResource(R.string.notices_always),
        ),
        mode,
    ) { chosen ->
        scope.launch { problem = model.setNotices(session, chosen) }
        if (chosen != NoticeMode.OFF && !permissions.canNotify && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            ask.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }
    val hint = when (mode) {
        NoticeMode.OFF -> R.string.notices_off_hint
        NoticeMode.SOMETIMES -> R.string.notices_sometimes_hint
        NoticeMode.ALWAYS -> R.string.notices_always_hint
    }
    Muted(stringResource(hint), Modifier.padding(top = 8.dp))
    Trouble(problem)
    if (mode != NoticeMode.OFF && !permissions.canNotify) {
        Missing(R.string.notices_blocked) { context.startActivity(notificationSettings(context)) }
    } else if (mode == NoticeMode.ALWAYS && !permissions.canListen) {
        Missing(R.string.notices_battery) { context.startActivity(batteryQuestion(context)) }
    }
}

@Composable
private fun Missing(what: Int, onAllow: () -> Unit) {
    Muted(stringResource(what), Modifier.padding(top = 12.dp, bottom = 6.dp))
    Secondary(stringResource(R.string.notices_allow), icon = R.drawable.ic_settings, onClick = onAllow)
}

private fun notificationSettings(context: Context) =
    Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)

/** Whoever has chosen to hear about everything at once is asked about the battery, and nobody else. */
@SuppressLint("BatteryLife")
private fun batteryQuestion(context: Context) =
    Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, "package:${context.packageName}".toUri())
