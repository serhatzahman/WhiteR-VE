package com.whiterve.android.ui.console

import android.view.KeyEvent
import com.whiterve.android.bridge.HeldKeys
import com.whiterve.android.bridge.SpecialKey

/**
 * On-screen keyboards change words while someone writes them. Consoles have already got the
 * beginning, so that only the difference is sent.
 */
class ComposingText {
    private var sent = ""

    /** How many characters have to be deleted, and what comes after that. */
    data class Difference(val deleted: Int, val added: String)

    fun change(text: String): Difference {
        val shared = sent.commonPrefixWith(text)
        // Pairs that belong to one character are deleted as one.
        val deleted = sent.codePointCount(shared.length, sent.length)
        val difference = Difference(deleted, text.substring(shared.length))
        sent = text
        return difference
    }

    fun finish() {
        sent = ""
    }
}

/** Keys of real keyboards that are not text. */
fun specialKey(code: Int): SpecialKey? = when (code) {
    KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER, KeyEvent.KEYCODE_DPAD_CENTER -> SpecialKey.Enter
    KeyEvent.KEYCODE_DEL -> SpecialKey.Backspace
    KeyEvent.KEYCODE_FORWARD_DEL -> SpecialKey.Delete
    KeyEvent.KEYCODE_TAB -> SpecialKey.Tab
    KeyEvent.KEYCODE_ESCAPE -> SpecialKey.Escape
    KeyEvent.KEYCODE_DPAD_UP -> SpecialKey.Up
    KeyEvent.KEYCODE_DPAD_DOWN -> SpecialKey.Down
    KeyEvent.KEYCODE_DPAD_LEFT -> SpecialKey.Left
    KeyEvent.KEYCODE_DPAD_RIGHT -> SpecialKey.Right
    KeyEvent.KEYCODE_MOVE_HOME -> SpecialKey.Home
    KeyEvent.KEYCODE_MOVE_END -> SpecialKey.End
    KeyEvent.KEYCODE_PAGE_UP -> SpecialKey.PageUp
    KeyEvent.KEYCODE_PAGE_DOWN -> SpecialKey.PageDown
    KeyEvent.KEYCODE_INSERT -> SpecialKey.Insert
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> SpecialKey.Function((code - KeyEvent.KEYCODE_F1 + 1).toUByte())
    else -> null
}

fun heldKeys(event: KeyEvent) = HeldKeys(
    control = event.isCtrlPressed,
    alt = event.isAltPressed && event.modifiers and KeyEvent.META_ALT_RIGHT_ON == 0,
    shift = event.isShiftPressed,
    system = event.isMetaPressed,
)
