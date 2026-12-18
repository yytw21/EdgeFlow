package com.edgeflow.app.pairing

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.MediaRecorder
import android.util.Log

/**
 * Listens on the microphone for the PC's near-ultrasonic pairing code while the pairing popup is
 * in the foreground. Prefers the UNPROCESSED source: noise suppression and AGC on the voice path
 * tend to filter out everything above ~8 kHz.
 */
class AcousticCodeListener(
    private val context: Context,
    private val onCode: (String) -> Unit
) {
    @Volatile
    private var running = false
    private var thread: Thread? = null

    fun hasPermission(): Boolean =
        context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED

    @SuppressLint("MissingPermission")
    fun start(): Boolean {
        if (running || !hasPermission()) return running
        val record = openRecord() ?: return false
        running = true
        thread = Thread({
            val rate = record.sampleRate
            val decoder = AcousticDecoder(rate)
            val buf = ShortArray(rate / 20)
            try {
                record.startRecording()
                while (running) {
                    val n = record.read(buf, 0, buf.size)
                    if (n <= 0) continue
                    decoder.push(buf, n)?.let { code ->
                        onCode(code)
                    }
                }
            } catch (t: Throwable) {
                Log.w("EdgeFlowAcoustic", "listener stopped: ${t.message}")
            } finally {
                try { record.stop() } catch (_: Throwable) {}
                record.release()
            }
        }, "EdgeFlow-AcousticRx").apply { isDaemon = true; start() }
        return true
    }

    fun stop() {
        running = false
        thread?.join(300)
        thread = null
    }

    @SuppressLint("MissingPermission")
    private fun openRecord(): AudioRecord? {
        val am = context.getSystemService(Context.AUDIO_SERVICE) as AudioManager
        val unprocessed = am.getProperty(AudioManager.PROPERTY_SUPPORT_AUDIO_SOURCE_UNPROCESSED) == "true"
        val sources = buildList {
            if (unprocessed) add(MediaRecorder.AudioSource.UNPROCESSED)
            add(MediaRecorder.AudioSource.VOICE_RECOGNITION)
            add(MediaRecorder.AudioSource.MIC)
        }
        for (source in sources) {
            for (rate in intArrayOf(48_000, 44_100)) {
                try {
                    val min = AudioRecord.getMinBufferSize(rate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
                    if (min <= 0) continue
                    val r = AudioRecord(source, rate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(min * 4, rate / 5 * 2))
                    if (r.state == AudioRecord.STATE_INITIALIZED) return r
                    r.release()
                } catch (_: Throwable) {
                }
            }
        }
        return null
    }
}
