package com.edgeflow.app.pairing

import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.sin

/**
 * Encoder half of the acoustic pairing modem, a port of `encode_frame_band` in
 * `crates/edgeflow-protocol/src/acoustic.rs`. The unit test compares its output sample by sample
 * with a WAV rendered by the Rust encoder.
 */
object AcousticEncoder {
    private const val DATA_TONES = 11
    private const val SYNC_MS = 200
    private const val SYMBOL_MS = 80
    private const val TAIL_MS = 120
    private const val AMPLITUDE = 0.5f

    /** `[SYNC, t1..t7]`, data tones 1..11; null for anything but 6 digits. */
    fun codeToTones(code: String): IntArray? {
        if (code.length != 6 || !code.all { it in '0'..'9' }) return null
        val digits = IntArray(6) { code[it] - '0' }
        val symbols = digits + AcousticDecoder.checkDigit(digits)
        val tones = IntArray(8)
        var prev = 0
        for (i in symbols.indices) {
            val v = (prev + 1 + symbols[i]) % DATA_TONES
            tones[i + 1] = v + 1
            prev = v
        }
        return tones
    }

    /** One frame as mono float samples, continuous phase, 10 ms fades, trailing silence. */
    fun encodeFrame(code: String, sampleRate: Int, baseHz: Double): FloatArray? {
        val tones = codeToTones(code) ?: return null
        fun ms(m: Int) = (sampleRate.toLong() * m / 1000).toInt()
        val total = ms(SYNC_MS) + 7 * ms(SYMBOL_MS)
        val out = FloatArray(total + ms(TAIL_MS))
        // Float phase accumulation like the Rust encoder, so both render the same samples.
        var phase = 0f
        var pos = 0
        val twoPi = (2 * PI).toFloat()
        for ((i, t) in tones.withIndex()) {
            val n = ms(if (i == 0) SYNC_MS else SYMBOL_MS)
            val step = twoPi * AcousticDecoder.toneHz(t, baseHz).toFloat() / sampleRate
            repeat(n) {
                out[pos++] = sin(phase) * AMPLITUDE
                phase = (phase + step) % twoPi
            }
        }
        val fade = minOf(ms(10), total / 2)
        for (i in 0 until fade) {
            val g = (0.5 - 0.5 * cos(PI * i / fade)).toFloat()
            out[i] *= g
            out[total - 1 - i] *= g
        }
        return out
    }

    fun toPcm16(samples: FloatArray): ShortArray =
        ShortArray(samples.size) { (samples[it].coerceIn(-1f, 1f) * 32767f).toInt().toShort() }
}
