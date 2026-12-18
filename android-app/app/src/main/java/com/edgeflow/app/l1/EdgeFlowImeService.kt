package com.edgeflow.app.l1

import android.inputmethodservice.InputMethodService
import android.os.Handler
import android.os.Looper
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.EditorInfo

/**
 * L1 Developer-Options-Free IME Service:
 * Receives forward keyboard events from Windows PC and injects native text / special keys
 * via InputConnection without requiring ADB or USB debugging.
 */
class EdgeFlowImeService : InputMethodService() {

    companion object {
        @Volatile
        private var instance: EdgeFlowImeService? = null

        fun isActive(): Boolean = instance != null

        fun dispatchForwardKey(action: Int, androidKeyCode: Int, metaMask: Int) {
            val svc = instance ?: return
            Handler(Looper.getMainLooper()).post {
                svc.handleKey(action, androidKeyCode, metaMask)
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        instance = this
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    override fun onCreateInputView(): View {
        return View(this).apply { visibility = View.GONE }
    }

    override fun onEvaluateInputViewShown(): Boolean = false

    override fun onStartInput(attribute: android.view.inputmethod.EditorInfo?, restarting: Boolean) {
        super.onStartInput(attribute, restarting)
        // As the default keyboard EdgeFlow may read the clipboard in the background.
        com.edgeflow.app.transport.EdgeFlowConnectionService.pushPhoneClipboard(this)
    }

    private fun handleKey(action: Int, keyCode: Int, metaMask: Int) {
        val ic = currentInputConnection ?: return
        if (action != 0) return // process on key DOWN

        val shift = (metaMask and 1) != 0
        val ctrl = (metaMask and 2) != 0
        val alt = (metaMask and 4) != 0

        if (ctrl) {
            when (keyCode) {
                KeyEvent.KEYCODE_A -> ic.performContextMenuAction(android.R.id.selectAll)
                KeyEvent.KEYCODE_C -> ic.performContextMenuAction(android.R.id.copy)
                KeyEvent.KEYCODE_X -> ic.performContextMenuAction(android.R.id.cut)
                KeyEvent.KEYCODE_V -> ic.performContextMenuAction(android.R.id.paste)
            }
            return
        }

        when (keyCode) {
            KeyEvent.KEYCODE_DEL -> ic.deleteSurroundingText(1, 0)
            KeyEvent.KEYCODE_FORWARD_DEL -> ic.deleteSurroundingText(0, 1)
            KeyEvent.KEYCODE_ENTER -> {
                if (!ic.performEditorAction(EditorInfo.IME_ACTION_SEND)) {
                    ic.commitText("\n", 1)
                }
            }
            KeyEvent.KEYCODE_SPACE -> ic.commitText(" ", 1)
            KeyEvent.KEYCODE_TAB -> ic.commitText("\t", 1)
            KeyEvent.KEYCODE_DPAD_UP,
            KeyEvent.KEYCODE_DPAD_DOWN,
            KeyEvent.KEYCODE_DPAD_LEFT,
            KeyEvent.KEYCODE_DPAD_RIGHT,
            KeyEvent.KEYCODE_ESCAPE -> {
                ic.sendKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, keyCode))
                ic.sendKeyEvent(KeyEvent(KeyEvent.ACTION_UP, keyCode))
            }
            else -> {
                val metaState = (if (shift) KeyEvent.META_SHIFT_ON else 0) or
                    (if (alt) KeyEvent.META_ALT_ON else 0)
                val ev = KeyEvent(0L, 0L, KeyEvent.ACTION_DOWN, keyCode, 0, metaState)
                val ch = ev.unicodeChar
                if (ch > 0) {
                    ic.commitText(ch.toChar().toString(), 1)
                } else {
                    ic.sendKeyEvent(ev)
                    ic.sendKeyEvent(KeyEvent(KeyEvent.ACTION_UP, keyCode))
                }
            }
        }
    }
}
