package com.whiterve.android.ui.console

import android.content.ClipData
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.platform.LocalClipboard
import androidx.compose.ui.platform.toClipEntry
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import com.whiterve.android.AppModel
import com.whiterve.android.R
import com.whiterve.android.bridge.HeldKeys
import com.whiterve.android.bridge.SpecialKey
import com.whiterve.android.data.Accent
import com.whiterve.android.ui.CertificateQuestion
import com.whiterve.android.ui.Primary
import com.whiterve.android.ui.Secondary
import com.whiterve.android.ui.Tool
import com.whiterve.android.ui.theme.WhiteR
import com.whiterve.android.ui.theme.WhiteRTheme
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Black in both themes, like the screens it shows. */
@Composable
fun ConsoleScreen(model: AppModel, session: ConsoleSession) {
    BackHandler(onBack = model::closeConsole)
    WhiteRTheme(isDark = true, model.preferences.value.accent.takeIf { WhiteR.colors.isDark } ?: Accent.PLATINUM) {
        var view by remember(session) { mutableStateOf<ConsoleView?>(null) }
        var isTouchpad by rememberSaveable { mutableStateOf(false) }
        Column(Modifier.fillMaxSize().background(Color.Black).safeDrawingPadding().imePadding()) {
            Bar(session, isTouchpad, { isTouchpad = it }, { view?.showKeyboard() }, model::closeConsole)
            // Views draw where they like otherwise.
            Box(Modifier.weight(1f).fillMaxWidth().clipToBounds()) {
                key(session) {
                    when (session) {
                        is ShellSession -> Shell(session) { view = it }
                        is PictureSession -> Screen(session, isTouchpad) { view = it }
                    }
                }
                Notice(session, model::closeConsole)
            }
            HorizontalDivider(color = WhiteR.colors.border)
            Strip(session)
        }
    }
}

@Composable
private fun Bar(session: ConsoleSession, isTouchpad: Boolean, onTouchpad: (Boolean) -> Unit, onKeyboard: () -> Unit, onClose: () -> Unit) {
    val clipboard = LocalClipboard.current
    val scope = rememberCoroutineScope()
    Row(Modifier.fillMaxWidth().height(48.dp), verticalAlignment = Alignment.CenterVertically) {
        Tool(R.drawable.ic_x, stringResource(R.string.close), onClick = onClose)
        Text(
            session.title,
            Modifier.weight(1f),
            style = MaterialTheme.typography.titleMedium,
            color = WhiteR.colors.text,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        val copy = stringResource(R.string.console_copy)
        val text = when (session) {
            is ShellSession -> session::text
            is PictureSession -> session.copied?.let { { it } }
            else -> null
        }
        if (text != null) {
            Tool(R.drawable.ic_copy, copy) {
                scope.launch { clipboard.setClipEntry(ClipData.newPlainText(session.title, text()).toClipEntry()) }
            }
        }
        Tool(R.drawable.ic_clipboard_paste, stringResource(R.string.console_paste)) {
            scope.launch {
                val clip = clipboard.getClipEntry()?.clipData ?: return@launch
                if (clip.itemCount > 0) clip.getItemAt(0).text?.let { session.paste(it.toString()) }
            }
        }
        if (session is PictureSession) {
            val sound = if (session.hasSound) R.string.screen_sound_off else R.string.screen_sound_on
            Tool(if (session.hasSound) R.drawable.ic_volume_2 else R.drawable.ic_volume_x, stringResource(sound)) {
                session.turnSound(!session.hasSound)
            }
            val about = if (isTouchpad) R.string.console_pointer_touch else R.string.console_pointer_pad
            val color = if (isTouchpad) WhiteR.colors.accent else WhiteR.colors.secondary
            Tool(R.drawable.ic_mouse_pointer_2, stringResource(about), color = color) { onTouchpad(!isTouchpad) }
        }
        Tool(R.drawable.ic_keyboard, stringResource(R.string.console_keyboard), onClick = onKeyboard)
    }
    HorizontalDivider(color = WhiteR.colors.border)
}

@Composable
private fun Shell(session: ShellSession, onReady: (ConsoleView) -> Unit) {
    val colors = WhiteR.colors
    val content = session.view
    AndroidView(
        { context ->
            TerminalPad(context, session).also {
                it.textColor = colors.text.toArgb()
                it.paperColor = Color.Black.toArgb()
                it.cursorColor = colors.accent.toArgb()
                onReady(it)
            }
        },
        Modifier.fillMaxSize().padding(horizontal = 4.dp),
        update = { it.content = content },
    )
}

@Composable
private fun Screen(session: PictureSession, isTouchpad: Boolean, onReady: (ConsoleView) -> Unit) {
    val revision = session.revision
    AndroidView(
        { context -> PicturePad(context, session).also(onReady) },
        Modifier.fillMaxSize(),
        update = {
            it.isTouchpad = isTouchpad
            if (revision > 0) it.update()
        },
    )
    session.missing?.let { missing ->
        LaunchedEffect(missing) {
            delay(4.seconds)
            session.missing = null
        }
        Text(
            stringResource(R.string.console_missing_keys, missing),
            Modifier.fillMaxWidth().background(WhiteR.colors.pressed).padding(8.dp),
            color = WhiteR.colors.warn,
            textAlign = TextAlign.Center,
            style = MaterialTheme.typography.bodySmall,
        )
    }
}

/** What is there instead of a picture. */
@Composable
private fun Notice(session: ConsoleSession, onClose: () -> Unit) {
    val phase = session.phase
    if (phase is ConsolePhase.UnknownCertificate) {
        CertificateQuestion(phase.fingerprint, stringResource(R.string.certificate_compare_guest), onClose) {
            (session as? PictureSession)?.onTrust?.invoke(phase.fingerprint)
            session.connect()
        }
    }
    if (phase is ConsolePhase.Live) {
        val isSilent = session is ShellSession && session.isSerial && session.view?.lines.orEmpty().all { it.runs.isEmpty() }
        if (isSilent) {
            Text(
                stringResource(R.string.console_silent),
                Modifier.padding(start = 16.dp, end = 16.dp, top = 48.dp),
                color = WhiteR.colors.muted,
                style = MaterialTheme.typography.bodyMedium,
            )
        }
        return
    }
    // What was there last can still be read.
    val hasContent = phase is ConsolePhase.Ended && session is ShellSession && session.view != null
    val alignment = if (hasContent) Alignment.BottomCenter else Alignment.Center
    Box(Modifier.fillMaxSize(), alignment) {
        Column(
            Modifier.fillMaxWidth().background(Color.Black.copy(alpha = 0.85f)).padding(20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (phase is ConsolePhase.Ended) {
                Text(stringResource(R.string.console_ended), color = WhiteR.colors.text, style = MaterialTheme.typography.titleMedium)
                phase.reason?.let {
                    Text(it, color = WhiteR.colors.muted, textAlign = TextAlign.Center, style = MaterialTheme.typography.bodySmall)
                }
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Secondary(stringResource(R.string.close), onClick = onClose)
                    Primary(stringResource(R.string.console_reconnect), icon = R.drawable.ic_refresh_cw, onClick = session::connect)
                }
            } else {
                CircularProgressIndicator(Modifier.size(26.dp), strokeWidth = 2.dp)
                val text = if (phase is ConsolePhase.AwaitsApproval) R.string.console_awaits else R.string.console_connecting
                Text(
                    stringResource(text),
                    color = WhiteR.colors.secondary,
                    textAlign = TextAlign.Center,
                    style = MaterialTheme.typography.bodyMedium,
                )
            }
        }
    }
}

/** Keys that keyboards on a phone do not have. */
@Composable
private fun Strip(session: ConsoleSession) {
    val isScreen = session is PictureSession
    fun held(control: Boolean = false, alt: Boolean = false, system: Boolean = false) =
        HeldKeys(control = control, alt = alt, shift = false, system = system)
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        if (isScreen) {
            Key("Ctrl+Alt+Del") { session.press(SpecialKey.Delete, held(control = true, alt = true)) }
            Key("Win+R") { session.type("r", held(system = true)) }
        }
        Key("Tab") { session.press(SpecialKey.Tab) }
        Key("Esc") { session.press(SpecialKey.Escape) }
        if (isScreen) Key("Alt+Tab") { session.press(SpecialKey.Tab, held(alt = true)) }
        val now = session.held
        Key("Ctrl", now.control) { session.held = now.copy(control = !now.control) }
        Key("Alt", now.alt) { session.held = now.copy(alt = !now.alt) }
        Key("Shift", now.shift) { session.held = now.copy(shift = !now.shift) }
        if (isScreen) Key("Win", now.system) { session.held = now.copy(system = !now.system) } else {
            Key("Ctrl+C") { session.type("c", held(control = true)) }
        }
        Arrow(R.drawable.ic_chevron_left, "Left") { session.press(SpecialKey.Left) }
        Arrow(R.drawable.ic_chevron_up, "Up") { session.press(SpecialKey.Up) }
        Arrow(R.drawable.ic_chevron_down, "Down") { session.press(SpecialKey.Down) }
        Arrow(R.drawable.ic_chevron_right, "Right") { session.press(SpecialKey.Right) }
        Key("Home") { session.press(SpecialKey.Home) }
        Key("End") { session.press(SpecialKey.End) }
        Key("PgUp") { session.press(SpecialKey.PageUp) }
        Key("PgDn") { session.press(SpecialKey.PageDown) }
        Key("Del") { session.press(SpecialKey.Delete) }
        for (number in 1..12) Key("F$number") { session.press(SpecialKey.Function(number.toUByte())) }
    }
}

@Composable
private fun Key(label: String, isHeld: Boolean = false, onPress: () -> Unit) {
    val colors = WhiteR.colors
    val shape = RoundedCornerShape(8.dp)
    Box(
        Modifier
            .height(38.dp)
            .clip(shape)
            .background(if (isHeld) colors.accent else colors.pressed)
            .border(1.dp, if (isHeld) colors.accent else colors.border, shape)
            .semantics { selected = isHeld }
            .clickable(onClick = onPress)
            .padding(horizontal = 12.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = if (isHeld) colors.onAccent else colors.text, style = MaterialTheme.typography.labelMedium)
    }
}

@Composable
private fun Arrow(icon: Int, about: String, onPress: () -> Unit) {
    val shape = RoundedCornerShape(8.dp)
    Box(
        Modifier.size(38.dp).clip(shape).background(WhiteR.colors.pressed).border(1.dp, WhiteR.colors.border, shape)
            .clickable(onClick = onPress),
        contentAlignment = Alignment.Center,
    ) { com.whiterve.android.ui.Picture(icon, tint = WhiteR.colors.text, about = about) }
}
