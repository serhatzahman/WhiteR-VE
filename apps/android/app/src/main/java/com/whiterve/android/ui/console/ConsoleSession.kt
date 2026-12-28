package com.whiterve.android.ui.console

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.graphics.createBitmap
import com.whiterve.android.bridge.ActionWatcher
import com.whiterve.android.bridge.BridgeException
import com.whiterve.android.bridge.Frame
import com.whiterve.android.bridge.HeldKeys
import com.whiterve.android.bridge.Keyboard
import com.whiterve.android.bridge.ScreenConsole
import com.whiterve.android.bridge.ScreenStatus
import com.whiterve.android.bridge.SpecialKey
import com.whiterve.android.bridge.TerminalConsole
import com.whiterve.android.bridge.TerminalStatus
import com.whiterve.android.bridge.TerminalView
import com.whiterve.android.data.explain
import java.nio.ByteBuffer
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

sealed interface ConsolePhase {
    data object Connecting : ConsolePhase
    data object AwaitsApproval : ConsolePhase
    data object Live : ConsolePhase
    data class UnknownCertificate(val fingerprint: String) : ConsolePhase

    /** With the reason, unless it is the usual end. */
    data class Ended(val reason: String?) : ConsolePhase
}

val NO_KEYS = HeldKeys(control = false, alt = false, shift = false, system = false)

/** A connection to a shell or a screen that someone looks at. */
abstract class ConsoleSession(
    protected val context: Context,
    val title: String,
    protected val scope: CoroutineScope,
) {
    var phase by mutableStateOf<ConsolePhase>(ConsolePhase.Connecting)
        protected set

    /** Keys of the strip that are held until another one is pressed. */
    var held by mutableStateOf(NO_KEYS)

    private var job: Job? = null

    protected val watcher = object : ActionWatcher {
        override fun working(share: Float?) = Unit

        override fun awaitsApproval() {
            phase = ConsolePhase.AwaitsApproval
        }
    }

    /** Returns when the connection has ended. */
    protected abstract suspend fun show(): String?

    fun connect() {
        job?.cancel()
        phase = ConsolePhase.Connecting
        job = scope.launch {
            phase = try {
                ConsolePhase.Ended(show())
            } catch (problem: BridgeException.UnknownCertificate) {
                ConsolePhase.UnknownCertificate(problem.fingerprint)
            } catch (problem: BridgeException) {
                ConsolePhase.Ended(context.explain(problem))
            }
        }
    }

    fun close() {
        job?.cancel()
    }

    protected fun takeHeld(more: HeldKeys): HeldKeys {
        val all = HeldKeys(
            control = held.control || more.control,
            alt = held.alt || more.alt,
            shift = held.shift || more.shift,
            system = held.system || more.system,
        )
        held = NO_KEYS
        return all
    }

    abstract fun type(text: String, with: HeldKeys = NO_KEYS)

    abstract fun press(key: SpecialKey, with: HeldKeys = NO_KEYS)

    abstract fun paste(text: String)
}

/** A shell in a container, or the serial console of a VM. */
class ShellSession(
    context: Context,
    title: String,
    /** Nothing arrives there until the guest writes something. */
    val isSerial: Boolean,
    scope: CoroutineScope,
    private val open: suspend (columns: UShort, rows: UShort, ActionWatcher) -> TerminalConsole,
) : ConsoleSession(context, title, scope) {
    private var console: TerminalConsole? = null
    private var size: Pair<Int, Int>? = null

    var view by mutableStateOf<TerminalView?>(null)
        private set

    /** The first size begins the connection. */
    fun resize(columns: Int, rows: Int) {
        val old = size
        if (old == columns to rows) return
        size = columns to rows
        if (old == null) connect() else console?.resize(columns.toUShort(), rows.toUShort())
    }

    override suspend fun show(): String? {
        val (columns, rows) = size ?: return null
        view = null
        open(columns.toUShort(), rows.toUShort(), watcher).use { opened ->
            console = opened
            // It may have changed in the meantime.
            size?.takeIf { it != columns to rows }?.let { opened.resize(it.first.toUShort(), it.second.toUShort()) }
            phase = ConsolePhase.Live
            var seen = 0uL
            try {
                while (true) {
                    when (val status = opened.wait(seen)) {
                        is TerminalStatus.Live -> {
                            seen = status.revision
                            view = withContext(Dispatchers.Default) { opened.view() }
                            // Nobody can read faster.
                            delay(16.milliseconds)
                        }
                        is TerminalStatus.Ended -> {
                            view = opened.view()
                            return status.reason
                        }
                    }
                }
            } finally {
                console = null
            }
        }
    }

    fun scroll(lines: Int) {
        console?.scroll(lines)
    }

    override fun type(text: String, with: HeldKeys) {
        console?.typeText(text, takeHeld(with))
    }

    override fun press(key: SpecialKey, with: HeldKeys) {
        console?.press(key, takeHeld(with))
    }

    override fun paste(text: String) {
        console?.paste(text)
    }

    fun text(): String = view?.lines.orEmpty().joinToString("\n") { line ->
        val text = StringBuilder()
        line.runs.forEach { run ->
            repeat(run.column.toInt() - text.length) { text.append(' ') }
            text.append(run.text)
        }
        text
    }.trimEnd()
}

/** The screen of a VM, or the desktop of a guest. */
class PictureSession(
    context: Context,
    title: String,
    private val keyboard: () -> Keyboard,
    scope: CoroutineScope,
    private val open: suspend (ActionWatcher) -> ScreenConsole,
) : ConsoleSession(context, title, scope) {
    private var console: ScreenConsole? = null

    var picture: Bitmap? = null
        private set

    /** Changes with the picture, which is always the same object. */
    var revision by mutableIntStateOf(0)
        private set

    /** Characters that nobody can type on the keyboard of the guest. */
    var missing by mutableStateOf<String?>(null)

    /** What was copied in the guest last. */
    var copied by mutableStateOf<String?>(null)
        private set

    var hasSound by mutableStateOf(false)
        private set

    private var speaker: Job? = null

    /** Remembers a certificate that someone has compared. */
    var onTrust: (String) -> Unit = {}

    fun turnSound(isOn: Boolean) {
        hasSound = isOn
        speaker?.cancel()
        val opened = console
        speaker = if (isOn && opened != null) scope.launch { opened.playSound() } else null
    }

    override suspend fun show(): String? = open(watcher).use { opened ->
        console = opened
        turnSound(hasSound)
        val clipboard = scope.launch {
            while (true) copied = opened.copied(copied) ?: break
        }
        try {
            watch(opened)
        } finally {
            console = null
            // They must not use it any more once it is closed.
            withContext(NonCancellable) { listOfNotNull(clipboard, speaker).forEach { it.cancelAndJoin() } }
        }
    }

    private suspend fun watch(opened: ScreenConsole): String? {
        var seen = 0uL
        var isWhole = true
        while (true) {
            when (val status = opened.wait(seen)) {
                is ScreenStatus.Live -> {
                    seen = status.revision
                    val frame = withContext(Dispatchers.Default) { opened.takePicture(isWhole) }
                    frame?.let(::draw)
                    isWhole = false
                    phase = ConsolePhase.Live
                }
                is ScreenStatus.Ended -> return status.reason
                is ScreenStatus.Connecting -> delay(16.milliseconds)
            }
        }
    }

    private fun draw(frame: Frame) {
        val (width, height) = frame.screenWidth.toInt() to frame.screenHeight.toInt()
        val old = picture
        val whole = if (old != null && old.width == width && old.height == height) old else createBitmap(width, height)
        val part = createBitmap(frame.width.toInt(), frame.height.toInt())
        part.copyPixelsFromBuffer(ByteBuffer.wrap(frame.pixels))
        Canvas(whole).drawBitmap(part, frame.x.toFloat(), frame.y.toFloat(), null)
        part.recycle()
        picture = whole
        revision += 1
    }

    fun point(x: Int, y: Int, left: Boolean = false, right: Boolean = false) {
        console?.point(x.toUShort(), y.toUShort(), left, false, right)
    }

    fun click(x: Int, y: Int, right: Boolean = false) {
        point(x, y)
        point(x, y, left = !right, right = right)
        point(x, y)
    }

    fun wheel(steps: Int) {
        console?.wheel(0, steps.coerceIn(-127, 127).toByte())
    }

    override fun type(text: String, with: HeldKeys) {
        val missing = console?.typeText(text, keyboard(), takeHeld(with)).orEmpty()
        if (missing.isNotEmpty()) this.missing = missing
    }

    override fun press(key: SpecialKey, with: HeldKeys) {
        console?.press(key, takeHeld(with))
    }

    /** Writes it, and gives it to the clipboard for characters that the keyboard does not have. */
    override fun paste(text: String) {
        console?.copy(text)
        type(text)
    }
}
