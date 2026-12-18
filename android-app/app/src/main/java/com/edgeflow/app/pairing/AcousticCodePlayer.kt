package com.edgeflow.app.pairing

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.util.Log

/** Loops this phone's pairing code in the phone -> PC band while the pairing popup is open. */
class AcousticCodePlayer {
    private var track: AudioTrack? = null

    fun start(code: String): Boolean {
        stop()
        val rate = 48_000
        val frame = AcousticEncoder.encodeFrame(code, rate, AcousticDecoder.BAND_PHONE_TO_PC) ?: return false
        val pcm = AcousticEncoder.toPcm16(frame)
        return try {
            val t = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build()
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(rate)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .build()
                )
                .setTransferMode(AudioTrack.MODE_STATIC)
                .setBufferSizeInBytes(pcm.size * 2)
                .build()
            t.write(pcm, 0, pcm.size)
            t.setLoopPoints(0, pcm.size, -1)
            t.play()
            track = t
            true
        } catch (e: Throwable) {
            Log.w("EdgeFlowAcoustic", "playback failed: ${e.message}")
            false
        }
    }

    fun stop() {
        track?.let {
            try { it.stop() } catch (_: Throwable) {}
            it.release()
        }
        track = null
    }
}
