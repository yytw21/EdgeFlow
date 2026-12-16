package com.edgeflow.app.audio_streamer

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.util.Log
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.net.SocketTimeoutException
import java.util.TreeMap

/**
 * Receives PC system audio (WASAPI Loopback 48kHz stereo) over UDP :27202:
 * - Decodes 4:1 IMA-ADPCM compressed packets (Magic 0xEF40, ~384kbps) with per-packet predictor state
 *   (backwards-compatible with raw PCM16 fallback).
 * - Uses a sequence-ordered Adaptive Jitter Buffer (~30ms pre-buffer, max 80ms cap) to eliminate
 *   Wi-Fi jitter pops/stutters while keeping end-to-end latency ultra-low.
 * - Auto-pauses AudioTrack when idle (>500ms) so it never holds the Bluetooth A2DP link unnecessarily.
 */
class AudioSpeakerPlayer(private val port: Int = 27202) {

    companion object {
        private const val AUDIO_PKT_MAGIC = 0xEF40
        private const val HEADER_LEN = 22
        private val INDEX_TABLE = intArrayOf(-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8)
        private val STEP_TABLE = intArrayOf(
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
            73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
            494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
            2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
            10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767
        )
    }

    @Volatile
    private var running = false
    private var socket: DatagramSocket? = null
    private var rxThread: Thread? = null
    private var playThread: Thread? = null
    private val jitterLock = Object()
    private val jitterQueue = TreeMap<Long, ShortArray>()
    private var lastPlayedSeq = -1L
    private var fallbackSeq = 0L
    private var rxCount = 0L

    fun isRunning(): Boolean = running

    fun ingestPacket(data: ByteArray, length: Int) {
        if (!running || length <= 0) return
        val decoded = decodeAdpcmPacket(data, length)
        val (seq, pcmShorts) = if (decoded != null) {
            decoded
        } else {
            val nShorts = length / 2
            val arr = ShortArray(nShorts)
            for (i in 0 until nShorts) {
                arr[i] = ((data[i * 2 + 1].toInt() shl 8) or (data[i * 2].toInt() and 0xFF)).toShort()
            }
            (++fallbackSeq) to arr
        }
        rxCount++
        synchronized(jitterLock) {
            if (lastPlayedSeq < 0 || seq > lastPlayedSeq || (lastPlayedSeq - seq) > 1000L) {
                jitterQueue[seq] = pcmShorts
                while (jitterQueue.size > 8) {
                    jitterQueue.pollFirstEntry()
                }
                jitterLock.notifyAll()
            }
        }
    }

    private fun decodeImaNibble(code: Int, state: IntArray, idxOffset: Int): Short {
        var pred = state[idxOffset]
        var idx = state[idxOffset + 1]
        val step = STEP_TABLE[idx]
        var delta = step shr 3
        if ((code and 4) != 0) delta += step
        if ((code and 2) != 0) delta += step shr 1
        if ((code and 1) != 0) delta += step shr 2
        pred = if ((code and 8) != 0) pred - delta else pred + delta
        if (pred > 32767) pred = 32767 else if (pred < -32768) pred = -32768
        idx += INDEX_TABLE[code and 0x0F]
        if (idx < 0) idx = 0 else if (idx > 88) idx = 88
        state[idxOffset] = pred
        state[idxOffset + 1] = idx
        return pred.toShort()
    }

    private fun decodeAdpcmPacket(data: ByteArray, len: Int): Pair<Long, ShortArray>? {
        if (len < HEADER_LEN) return null
        val magic = ((data[0].toInt() and 0xFF) shl 8) or (data[1].toInt() and 0xFF)
        if (magic != AUDIO_PKT_MAGIC) return null

        val seq = ((data[2].toLong() and 0xFF) shl 24) or
            ((data[3].toLong() and 0xFF) shl 16) or
            ((data[4].toLong() and 0xFF) shl 8) or
            (data[5].toLong() and 0xFF)

        val lPred = ((data[15].toInt() shl 8) or (data[14].toInt() and 0xFF)).toShort().toInt()
        val lIdx = (data[16].toInt() and 0xFF).coerceIn(0, 88)
        val rPred = ((data[18].toInt() shl 8) or (data[17].toInt() and 0xFF)).toShort().toInt()
        val rIdx = (data[19].toInt() and 0xFF).coerceIn(0, 88)
        val frames = (((data[20].toInt() and 0xFF) shl 8) or (data[21].toInt() and 0xFF))
            .coerceAtMost(len - HEADER_LEN)

        val st = intArrayOf(lPred, lIdx, rPred, rIdx)
        val out = ShortArray(frames * 2)
        for (i in 0 until frames) {
            val b = data[HEADER_LEN + i].toInt() and 0xFF
            out[i * 2] = decodeImaNibble(b and 0x0F, st, 0)
            out[i * 2 + 1] = decodeImaNibble((b ushr 4) and 0x0F, st, 2)
        }
        return seq to out
    }

    fun start() {
        if (running) return
        running = true
        synchronized(jitterLock) {
            jitterQueue.clear()
            lastPlayedSeq = -1L
        }

        val minBuf = AudioTrack.getMinBufferSize(
            48000, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT
        )
        val track = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setSampleRate(48000)
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                    .build()
            )
            .setBufferSizeInBytes(maxOf(minBuf * 2, 16384))
            .setTransferMode(AudioTrack.MODE_STREAM)
            .build()

        // Receiver thread: decodes IMA-ADPCM packets and inserts into sequence-ordered Jitter Buffer
        rxThread = Thread({
            try {
                val listenPort = this@AudioSpeakerPlayer.port
                val sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    bind(InetSocketAddress(listenPort))
                    soTimeout = 500
                }
                socket = sock
                Log.i("EdgeFlowAudio", "Listening for IMA-ADPCM 4:1 PC audio on UDP :$listenPort")
                val buf = ByteArray(2048)
                val pkt = DatagramPacket(buf, buf.size)
                while (running) {
                    try {
                        sock.receive(pkt)
                        if (pkt.length <= 0) continue
                        ingestPacket(pkt.data, pkt.length)
                    } catch (_: SocketTimeoutException) {
                        // Idle timeout handled by playback thread
                    }
                }
            } catch (e: Throwable) {
                Log.e("EdgeFlowAudio", "AudioSpeakerPlayer RX error: ${e.message}")
            } finally {
                synchronized(jitterLock) { jitterLock.notifyAll() }
                try { socket?.close() } catch (_: Throwable) {}
            }
        }, "EdgeFlow-SpeakerRx").apply { isDaemon = true; start() }

        // Playback thread: drains Jitter Buffer smoothly into AudioTrack with 30ms pre-buffer
        playThread = Thread({
            var playing = false
            try {
                while (running) {
                    var pcm: ShortArray? = null
                    synchronized(jitterLock) {
                        if (!playing) {
                            // Pre-buffer 3 packets (~30ms) before starting playback to absorb Wi-Fi jitter
                            if (jitterQueue.size < 3) {
                                jitterLock.wait(500)
                            }
                            if (jitterQueue.size >= 2) {
                                val first = jitterQueue.pollFirstEntry()
                                if (first != null) {
                                    lastPlayedSeq = first.key
                                    pcm = first.value
                                }
                            }
                        } else {
                            if (jitterQueue.isEmpty()) {
                                jitterLock.wait(500)
                            }
                            val next = jitterQueue.pollFirstEntry()
                            if (next != null) {
                                lastPlayedSeq = next.key
                                pcm = next.value
                            }
                        }
                    }

                    val samples = pcm
                    if (samples != null) {
                        if (!playing) {
                            track.play()
                            playing = true
                        }
                        track.write(samples, 0, samples.size)
                    } else if (playing) {
                        // >500ms silence -> auto-pause AudioTrack to release Bluetooth A2DP link
                        try { track.pause(); track.flush() } catch (_: Throwable) {}
                        playing = false
                        synchronized(jitterLock) { lastPlayedSeq = -1L }
                    }
                }
            } catch (_: Throwable) {
            } finally {
                try { track.stop(); track.release() } catch (_: Throwable) {}
            }
        }, "EdgeFlow-SpeakerPlay").apply { isDaemon = true; start() }
    }

    fun stop() {
        running = false
        try { socket?.close() } catch (_: Throwable) {}
        rxThread?.join(300)
        playThread?.join(300)
        rxThread = null
        playThread = null
    }
}
