package com.edgeflow.app.ui

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.widget.Toast
import com.edgeflow.app.transport.EdgeFlowConnectionService

/**
 * Transparent zero-animation activity for:
 * 1. Text-selection menu ("发送到电脑", ACTION_PROCESS_TEXT)
 * 2. System Share sheet ("发送到 EdgeFlow 电脑", ACTION_SEND)
 * 3. Notification bar "同步剪贴板" button (briefly acquires window focus on Android 10+ to read clipboard)
 */
class ClipboardSyncActivity : Activity() {

    companion object {
        const val ACTION_SYNC_CLIPBOARD = "com.edgeflow.app.ACTION_SYNC_CLIPBOARD"
    }

    private var waitingForFocusSync = false
    private var handled = false
    private val handler = Handler(Looper.getMainLooper())

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        overridePendingTransition(0, 0)

        when (intent?.action) {
            Intent.ACTION_PROCESS_TEXT -> {
                val selected = intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)?.toString()
                if (!selected.isNullOrEmpty()) {
                    sendDirect(selected)
                } else {
                    finishSilently()
                }
            }
            Intent.ACTION_SEND -> {
                val shared = intent.getStringExtra(Intent.EXTRA_TEXT)
                    ?: intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
                if (!shared.isNullOrEmpty()) {
                    sendDirect(shared)
                } else {
                    finishSilently()
                }
            }
            else -> {
                waitingForFocusSync = true
                // Safety timeout so the invisible activity never lingers if focus doesn't arrive
                handler.postDelayed({ finishSilently() }, 1200L)
            }
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus && waitingForFocusSync && !handled) {
            handled = true
            tryReadAndSendClipboard(allowRetry = true)
        }
    }

    private fun tryReadAndSendClipboard(allowRetry: Boolean) {
        val text = try {
            (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager)
                .primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString()
        } catch (_: Throwable) {
            null
        }
        if (!text.isNullOrEmpty()) {
            val ok = EdgeFlowConnectionService.sendClipboardText(this, text)
            Toast.makeText(
                this,
                if (ok) "已同步到电脑：${text.take(20)}" else "未连接电脑，请先连接",
                Toast.LENGTH_SHORT
            ).show()
            finishSilently()
        } else if (allowRetry) {
            handler.postDelayed({ tryReadAndSendClipboard(allowRetry = false) }, 140L)
        } else {
            Toast.makeText(this, "手机剪贴板为空", Toast.LENGTH_SHORT).show()
            finishSilently()
        }
    }

    private fun sendDirect(text: String) {
        handled = true
        val ok = EdgeFlowConnectionService.sendClipboardText(this, text)
        if (ok) {
            try {
                (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager)
                    .setPrimaryClip(ClipData.newPlainText("EdgeFlow", text))
            } catch (_: Throwable) {}
        }
        Toast.makeText(
            this,
            if (ok) "已发送到电脑剪贴板：${text.take(20)}" else "未连接电脑，请先连接",
            Toast.LENGTH_SHORT
        ).show()
        finishSilently()
    }

    private fun finishSilently() {
        handler.removeCallbacksAndMessages(null)
        if (!isFinishing) {
            finish()
            overridePendingTransition(0, 0)
        }
    }
}
