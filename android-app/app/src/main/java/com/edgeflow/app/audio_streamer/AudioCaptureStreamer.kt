package com.edgeflow.app.audio_streamer

import android.annotation.SuppressLint
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.SystemClock
import com.edgeflow.app.transport.EdgeFlowClient

class AudioCaptureStreamer(private val client: EdgeFlowClient) {
    companion object {
        const val SAMPLE_RATE = 48000
        const val FRAME_SAMPLES = 480 // 10ms
        const val FRAME_BYTES = FRAME_SAMPLES * 2 * 2 // stereo 16-bit = 1920 bytes
    }

    @Volatile
    private var running = false
    private var thread: Thread? = null

    fun isRunning(): Boolean = running

    @SuppressLint("MissingPermission")
    fun start() {
        if (running) return
        running = true
        thread = Thread({
            val minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT
            )
            val rec = AudioRecord(
                MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_16BIT,
                maxOf(minBuf, FRAME_BYTES * 4)
            )
            if (rec.state != AudioRecord.STATE_INITIALIZED) {
                rec.release()
                running = false
                return@Thread
            }
            val buf = ByteArray(FRAME_BYTES)
            try {
                rec.startRecording()
                while (running) {
                    val read = rec.read(buf, 0, buf.size)
                    if (read > 0) {
                        val ptsUs = SystemClock.elapsedRealtimeNanos() / 1000L
                        client.sendAudioPcm(buf, read, ptsUs)
                    }
                }
            } finally {
                try { rec.stop() } catch (_: Throwable) {}
                rec.release()
            }
        }, "EdgeFlow-AudioCap").apply { start() }
    }

    fun stop() {
        running = false
        thread?.join(500)
        thread = null
    }
}
