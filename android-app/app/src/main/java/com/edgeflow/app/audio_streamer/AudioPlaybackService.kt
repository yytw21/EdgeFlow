package com.edgeflow.app.audio_streamer

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import com.edgeflow.app.ui.MainActivity

/**
 * Foreground mediaPlayback service that keeps UDP :27202 PC->Phone audio alive
 * when EdgeFlow is backgrounded and the phone screen is turned off.
 * Holds PARTIAL_WAKE_LOCK + WIFI_MODE_FULL_LOW_LATENCY to prevent Doze/Wi-Fi sleep.
 */
class AudioPlaybackService : Service() {

    companion object {
        private const val CHANNEL_ID = "edgeflow_audio_playback"
        private const val NOTIF_ID = 27202
        @Volatile
        private var running = false
        @Volatile
        private var activeInstance: AudioPlaybackService? = null

        fun isRunning(): Boolean = running

        fun pushAudioPacket(data: ByteArray, length: Int) {
            activeInstance?.player?.ingestPacket(data, length)
        }

        fun start(context: Context) {
            val intent = Intent(context, AudioPlaybackService::class.java)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, AudioPlaybackService::class.java))
        }
    }

    private var player: AudioSpeakerPlayer? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null

    override fun onCreate() {
        super.onCreate()
        ensureChannel()
        val notif = buildNotification()
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
            } else {
                startForeground(NOTIF_ID, notif)
            }
        } catch (e: Throwable) {
            Log.e("EdgeFlowAudio", "startForeground failed: ${e.message}")
        }

        try {
            val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "EdgeFlow::AudioPlayback").apply {
                setReferenceCounted(false)
                acquire()
            }
        } catch (e: Throwable) {
            Log.w("EdgeFlowAudio", "WakeLock acquire failed: ${e.message}")
        }

        try {
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = wm.createWifiLock(mode, "EdgeFlow::AudioWifiLock").apply {
                setReferenceCounted(false)
                acquire()
            }
        } catch (e: Throwable) {
            Log.w("EdgeFlowAudio", "WifiLock acquire failed: ${e.message}")
        }

        player = AudioSpeakerPlayer(27202).also { it.start() }
        activeInstance = this
        running = true
        Log.i("EdgeFlowAudio", "AudioPlaybackService started (screen-off ready)")
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        return START_STICKY
    }

    override fun onDestroy() {
        running = false
        if (activeInstance === this) activeInstance = null
        try { player?.stop() } catch (_: Throwable) {}
        player = null
        try { if (wifiLock?.isHeld == true) wifiLock?.release() } catch (_: Throwable) {}
        try { if (wakeLock?.isHeld == true) wakeLock?.release() } catch (_: Throwable) {}
        wifiLock = null
        wakeLock = null
        Log.i("EdgeFlowAudio", "AudioPlaybackService stopped")
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun ensureChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val ch = NotificationChannel(
                CHANNEL_ID,
                "EdgeFlow 音频互联",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = "保持后台与熄屏状态下持续接收电脑声音"
                setShowBadge(false)
            }
            nm.createNotificationChannel(ch)
        }
    }

    private fun buildNotification(): Notification {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(
            this, 0, openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        return builder
            .setContentTitle("EdgeFlow 音频互联运行中")
            .setContentText("支持后台与熄屏持续播放电脑声音")
            .setSmallIcon(android.R.drawable.stat_sys_headset)
            .setContentIntent(pi)
            .setOngoing(true)
            .build()
    }
}
