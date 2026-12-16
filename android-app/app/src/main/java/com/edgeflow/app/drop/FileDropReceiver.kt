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
import java.io.OutputStream
import java.util.concurrent.ConcurrentHashMap

/**
 * Receives PC -> phone drag-and-drop files. Frames arrive only through the authenticated,
 * encrypted EdgeLink session (no listening socket of its own). One instance per session:
 * [abortAll] removes half-written gallery entries when the session ends.
 */
class FileDropReceiver(
    private val context: Context,
    private val onStatus: (String) -> Unit
) {
    companion object {
        private const val TAG = "EdgeFlowDrop"
        private const val TCP_DRAG_FILE_START = 0x30
        private const val TCP_DRAG_FILE_CHUNK = 0x31
        private const val TCP_DRAG_FILE_COMMIT_DROP = 0x32
        private const val TCP_DRAG_FILE_ABORT = 0x33
        private const val MAX_PENDING = 4
        private const val MAX_FILE_BYTES = 8L * 1024 * 1024 * 1024

        private val PUBLISH_PACKAGES = setOf(
            "com.ss.android.ugc.aweme",   // 抖音
            "com.xingin.xhs",             // 小红书
            "com.smile.gifmaker",         // 快手
            "tv.danmaku.bili",            // B站
            "com.tencent.mm"              // 微信
        )
    }

    private class PendingDrop(
        val uri: Uri,
        val mime: String,
        val fileName: String,
        val stream: OutputStream,
        val declaredSize: Long,
        var written: Long = 0
    )

    private val pending = ConcurrentHashMap<Int, PendingDrop>()

    fun handleFrame(type: Int, payload: ByteArray) {
        try {
            when (type) {
                TCP_DRAG_FILE_START -> handleStart(payload)
                TCP_DRAG_FILE_CHUNK -> handleChunk(payload)
                TCP_DRAG_FILE_COMMIT_DROP -> handleCommit(payload)
                TCP_DRAG_FILE_ABORT -> handleAbort(payload)
            }
        } catch (t: Throwable) {
            Log.w(TAG, "drop frame failed: ${t.message}")
        }
    }

    /** Drops every unfinished transfer (session closed or failed). */
    fun abortAll() {
        for (id in pending.keys.toList()) {
            val d = pending.remove(id) ?: continue
            discard(d)
        }
    }

    private fun discard(d: PendingDrop) {
        try { d.stream.close() } catch (_: Throwable) {}
        try { context.contentResolver.delete(d.uri, null, null) } catch (_: Throwable) {}
    }

    private fun sanitizeName(raw: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\')
            .filter { it.code >= 0x20 && it !in "<>:\"|?*" }
            .trim().trimStart('.')
            .take(120)
        return base.ifEmpty { "EdgeFlow_${System.currentTimeMillis()}" }
    }

    private fun handleStart(payload: ByteArray) {
        val bb = java.nio.ByteBuffer.wrap(payload)
        val fileId = bb.int
        val _size = bb.long
        val nameLen = bb.short.toInt() and 0xFFFF
        val nameBytes = ByteArray(nameLen).also { bb.get(it) }
        val mimeLen = bb.short.toInt() and 0xFFFF
        val mimeBytes = ByteArray(mimeLen).also { bb.get(it) }
        val fileName = sanitizeName(String(nameBytes, Charsets.UTF_8))
        val mime = String(mimeBytes, Charsets.UTF_8).lowercase()
        if (!(mime.startsWith("image/") || mime.startsWith("video/")) || mime.length > 64) return
        if (_size < 0 || _size > MAX_FILE_BYTES) return
        if (pending.size >= MAX_PENDING || pending.containsKey(fileId)) return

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
        val os = context.contentResolver.openOutputStream(uri) ?: run {
            context.contentResolver.delete(uri, null, null)
            return
        }
        pending[fileId] = PendingDrop(uri, mime, fileName, os, _size)
        onStatus("预传中 (IS_PENDING=1): $fileName")
    }

    private fun handleChunk(payload: ByteArray) {
        if (payload.size < 12) return
        val bb = java.nio.ByteBuffer.wrap(payload)
        val fileId = bb.int
        val _offset = bb.long
        val drop = pending[fileId] ?: return
        val n = payload.size - 12
        if (drop.written + n > drop.declaredSize) {
            pending.remove(fileId)
            discard(drop)
            onStatus("传输数据超出声明大小，已丢弃: ${drop.fileName}")
            return
        }
        drop.stream.write(payload, 12, n)
        drop.written += n
    }

    private fun handleCommit(payload: ByteArray) {
        if (payload.size < 4) return
        val fileId = java.nio.ByteBuffer.wrap(payload).int
        val drop = pending.remove(fileId) ?: return
        if (drop.written != drop.declaredSize) {
            discard(drop)
            onStatus("传输不完整，已丢弃: ${drop.fileName}")
            return
        }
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
        discard(drop)
        onStatus("已取消并清理临时文件: ${drop.fileName}")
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
