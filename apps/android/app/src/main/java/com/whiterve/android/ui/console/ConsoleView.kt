package com.whiterve.android.ui.console

import android.annotation.SuppressLint
import android.content.Context
import android.text.InputType
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import com.whiterve.android.bridge.SpecialKey

/** Takes what someone types, on the screen or on a real keyboard. */
@SuppressLint("ViewConstructor")
abstract class ConsoleView(context: Context, protected val session: ConsoleSession) : View(context) {
    private val composing = ComposingText()

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        // Every key belongs to the guest, even those that would leave the console.
        defaultFocusHighlightEnabled = false
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        // Real keyboards work right away.
        post { requestFocus() }
    }

    /** The keyboard would stay on top of the page that comes next. */
    override fun onDetachedFromWindow() {
        context.getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(windowToken, 0)
        super.onDetachedFromWindow()
    }

    fun showKeyboard() {
        requestFocus()
        context.getSystemService(InputMethodManager::class.java).showSoftInput(this, 0)
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(info: EditorInfo): InputConnection {
        // Keyboards do not guess words then, and do not learn them.
        info.inputType = InputType.TYPE_CLASS_TEXT or
            InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
            InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        info.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or
            EditorInfo.IME_ACTION_NONE
        composing.finish()
        return Input()
    }

    private fun send(text: String) {
        text.split('\n').forEachIndexed { index, line ->
            if (index > 0) session.press(SpecialKey.Enter)
            if (line.isNotEmpty()) session.type(line)
        }
    }

    private fun change(text: String) {
        val difference = composing.change(text)
        repeat(difference.deleted) { session.press(SpecialKey.Backspace) }
        send(difference.added)
    }

    private inner class Input : BaseInputConnection(this, false) {
        override fun setComposingText(text: CharSequence, position: Int): Boolean {
            change(text.toString())
            return true
        }

        override fun commitText(text: CharSequence, position: Int): Boolean {
            change(text.toString())
            composing.finish()
            return true
        }

        override fun finishComposingText(): Boolean {
            composing.finish()
            return true
        }

        override fun deleteSurroundingText(before: Int, after: Int): Boolean {
            repeat(before) { session.press(SpecialKey.Backspace) }
            repeat(after) { session.press(SpecialKey.Delete) }
            return true
        }

        override fun performEditorAction(action: Int): Boolean {
            session.press(SpecialKey.Enter)
            return true
        }
    }

    /** Real keys go to the guest directly. On-screen keyboards would change them, and their order. */
    override fun onKeyPreIme(code: Int, event: KeyEvent): Boolean = when (event.action) {
        KeyEvent.ACTION_DOWN -> send(code, event)
        // The end of what was taken above.
        KeyEvent.ACTION_UP -> specialKey(code) != null || event.unicodeChar > 0
        else -> false
    }

    /** What comes from on-screen keyboards as keys, such as Enter. */
    override fun onKeyDown(code: Int, event: KeyEvent): Boolean = send(code, event) || super.onKeyDown(code, event)

    private fun send(code: Int, event: KeyEvent): Boolean {
        val held = heldKeys(event)
        val key = specialKey(code)
        if (key != null) {
            session.press(key, held)
            return true
        }
        // With these, the key itself matters, and not what it would write.
        val isShortcut = held.control || held.alt || held.system
        val char = event.getUnicodeChar(if (isShortcut) 0 else event.metaState)
        if (char <= 0) return false
        session.type(String(Character.toChars(char)), if (isShortcut) held else NO_KEYS)
        return true
    }
}
