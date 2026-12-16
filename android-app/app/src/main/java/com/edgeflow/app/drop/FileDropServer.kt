package com.edgeflow.app.drop

import android.app.usage.UsageStatsManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import android.util.Log
import java.io.DataInputStream
import java.io.OutputStream
import java.net.ServerSocket
import java.util.concurrent.ConcurrentHashMap

class FileDropServer(
    private val context: Context,
    private val port: Int = 27201,
    private val onCamCtrl: (String) -> Unit,
    private val onStatus: (String) -> Unit
) {
    companion object {
        private const val TAG = "EdgeFlowDrop"
        private const val TCP_CAM_CTRL = 0x20
        private const val TCP_DRAG_FILE_START = 0x30
        private const val TCP_DRAG_FILE_CHUNK = 0x31
        private const val TCP_DRAG_FILE_COMMIT_DROP = 0x32
        private const val TCP_DRAG_FILE_ABORT = 0x33
        private const val TCP_NOTIFICATION = 0x50
        private const val TCP_CLIPBOARD_SYNC = 0x51

        private val PUBLISH_PACKAGES = setOf(
            "com.ss.android.ugc.aweme",   // 抖音
            "com.xingin.xhs",             // 小红书
            "com.smile.gifmaker",         // 快手
            "tv.danmaku.bili",            // B站
            "com.tencent.mm"              // 微信
        )
    }

    private data class PendingDrop(
        val uri: Uri,
        val mime: String,
        val fileName: String,
        val stream: OutputStream
    )

    private val pending = ConcurrentHashMap<Int, PendingDrop>()
    @Volatile
    private var running = false
    private var serverSocket: ServerSocket? = null

    fun start() {
        if (running) return
        running = true
        Thread({
            try {
                val ss = ServerSocket(port).apply { reuseAddress = true }
                serverSocket = ss
                onStatus("TCP 控制/拖拽直投服务监听 :$port")
                while (running) {
                    val sock = ss.accept()
                    sock.tcpNoDelay = true
                    Thread { handleConn(sock) }.start()
                }
            } catch (t: Throwable) {
                if (running) Log.e(TAG, "Server error", t)
            }
        }, "EdgeFlow-DropServer").start()
    }

    fun stop() {
        running = false
        try { serverSocket?.close() } catch (_: Throwable) {}
    }

    private fun handleConn(sock: java.net.Socket) {
        sock.use { s ->
            val inp = DataInputStream(s.getInputStream())
            try {
                while (running) {
                    val totalLen = inp.readInt()
                    if (totalLen <= 0 || totalLen > 16 * 1024 * 1024) break
                    val msgType = inp.readUnsignedByte()
                    val payload = ByteArray(totalLen - 1)
                    if (payload.isNotEmpty()) inp.readFully(payload)

                    when (msgType) {
                        TCP_CAM_CTRL -> onCamCtrl(String(payload, Charsets.UTF_8))
                        TCP_DRAG_FILE_START -> handleStart(payload)
                        TCP_DRAG_FILE_CHUNK -> handleChunk(payload)
                        TCP_DRAG_FILE_COMMIT_DROP -> handleCommit(payload)
                        TCP_DRAG_FILE_ABORT -> handleAbort(payload)
                        TCP_NOTIFICATION -> handleNotification(String(payload, Charsets.UTF_8))
                        TCP_CLIPBOARD_SYNC -> handleClipboard(String(payload, Charsets.UTF_8))
                    }
                }
            } catch (_: Throwable) {
            }
        }
    }

    private fun handleStart(payload: ByteArray) {
        val bb = java.nio.ByteBuffer.wrap(payload)
        val fileId = bb.int
        val _size = bb.long
        val nameLen = bb.short.toInt() and 0xFFFF
        val nameBytes = ByteArray(nameLen).also { bb.get(it) }
        val mimeLen = bb.short.toInt() and 0xFFFF
        val mimeBytes = ByteArray(mimeLen).also { bb.get(it) }
        val fileName = String(nameBytes, Charsets.UTF_8)
        val mime = String(mimeBytes, Charsets.UTF_8)

        val collection = if (mime.startsWith("video/")) {
            MediaStore.Video.Media.EXTERNAL_CONTENT_URI
        } else {
            MediaStore.Images.Media.EXTERNAL_CONTENT_URI
        }
        val values = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, fileName)
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            if (Build.VERSION.SDK_INT >= 29) {
                put(MediaStore.MediaColumns.RELATIVE_PATH, "DCIM/Camera")
                put(MediaStore.MediaColumns.IS_PENDING, 1)
            }
        }
        val uri = context.contentResolver.insert(collection, values) ?: return
        val os = context.contentResolver.openOutputStream(uri) ?: return
        pending[fileId] = PendingDrop(uri, mime, fileName, os)
        onStatus("预传中 (IS_PENDING=1): $fileName")
    }

    private fun handleChunk(payload: ByteArray) {
        if (payload.size < 12) return
        val bb = java.nio.ByteBuffer.wrap(payload)
        val fileId = bb.int
        val _offset = bb.long
        val drop = pending[fileId] ?: return
        drop.stream.write(payload, 12, payload.size - 12)
    }

    private fun handleCommit(payload: ByteArray) {
        if (payload.size < 4) return
        val fileId = java.nio.ByteBuffer.wrap(payload).int
        val drop = pending.remove(fileId) ?: return
        try {
            drop.stream.flush()
            drop.stream.close()
        } catch (_: Throwable) {}

        val nowSec = System.currentTimeMillis() / 1000L
        val doneValues = ContentValues().apply {
            if (Build.VERSION.SDK_INT >= 29) {
                put(MediaStore.MediaColumns.IS_PENDING, 0)
            }
            put(MediaStore.MediaColumns.DATE_ADDED, nowSec)
            put(MediaStore.MediaColumns.DATE_MODIFIED, nowSec)
        }
        context.contentResolver.update(drop.uri, doneValues, null, null)
        MediaScannerConnection.scanFile(context, arrayOf("/sdcard/DCIM/Camera/${drop.fileName}"), arrayOf(drop.mime), null)
        onStatus("已原片置顶相册第1格: ${drop.fileName}")

        // If a supported social app was in foreground, launch one-step ACTION_SEND publish editor
        detectForegroundSocialApp()?.let { pkg ->
            try {
                val intent = Intent(Intent.ACTION_SEND).apply {
                    type = drop.mime
                    putExtra(Intent.EXTRA_STREAM, drop.uri)
                    setPackage(pkg)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                context.startActivity(intent)
                onStatus("已直投至前台发布页: $pkg")
            } catch (_: Throwable) {}
        }
    }

    private fun handleAbort(payload: ByteArray) {
        if (payload.size < 4) return
        val fileId = java.nio.ByteBuffer.wrap(payload).int
        val drop = pending.remove(fileId) ?: return
        try { drop.stream.close() } catch (_: Throwable) {}
        context.contentResolver.delete(drop.uri, null, null)
        onStatus("已取消并清理临时文件: ${drop.fileName}")
    }

    private fun handleNotification(raw: String) {
        val parts = raw.split("|", limit = 2)
        val title = parts.getOrElse(0) { "EdgeFlow" }
        val body = parts.getOrElse(1) { raw }
        onStatus("收到电脑通知: $title - $body")
        try {
            val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as android.app.NotificationManager
            val chId = "edgeflow_sync"
            if (Build.VERSION.SDK_INT >= 26) {
                nm.createNotificationChannel(android.app.NotificationChannel(chId, "EdgeFlow 通知互通", android.app.NotificationManager.IMPORTANCE_HIGH))
            }
            val nb = if (Build.VERSION.SDK_INT >= 26) {
                android.app.Notification.Builder(context, chId)
            } else {
                @Suppress("DEPRECATION")
                android.app.Notification.Builder(context)
            }
            nm.notify((System.currentTimeMillis() % 10000).toInt(), nb.setSmallIcon(android.R.drawable.ic_dialog_info).setContentTitle(title).setContentText(body).build())
        } catch (_: Throwable) {}
    }

    private fun handleClipboard(text: String) {
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            try {
                val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as android.content.ClipboardManager
                cm.setPrimaryClip(android.content.ClipData.newPlainText("EdgeFlow", text))
                onStatus("已同步电脑剪贴板: ${text.take(24)}")
            } catch (_: Throwable) {}
        }
    }

    private fun detectForegroundSocialApp(): String? {
        return try {
            val usm = context.getSystemService(Context.USAGE_STATS_SERVICE) as? UsageStatsManager ?: return null
            val now = System.currentTimeMillis()
            val stats = usm.queryUsageStats(UsageStatsManager.INTERVAL_DAILY, now - 10_000, now)
            val recent = stats?.maxByOrNull { it.lastTimeUsed }?.packageName
            if (recent != null && recent in PUBLISH_PACKAGES) recent else null
        } catch (_: Throwable) {
            null
        }
    }
}
