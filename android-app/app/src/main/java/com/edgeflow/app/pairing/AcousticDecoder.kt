package com.edgeflow.app.pairing

import kotlin.math.PI
import kotlin.math.cos

/**
 * Streaming decoder for the near-ultrasonic pairing code. A line-by-line port of
 * `crates/edgeflow-protocol/src/acoustic.rs` (see that file for the frame format and rationale),
 * tested against a WAV fixture produced by the Rust encoder. Pure Kotlin, no Android types.
 */
class AcousticDecoder(sampleRate: Int, private val baseHz: Double = BAND_PC_TO_PHONE) {

    companion object {
        /** PC -> phone band (the phone listens here). */
        const val BAND_PC_TO_PHONE = 17_500.0
        /** Phone -> PC band (the phone plays here); 250 Hz guard to the other band. */
        const val BAND_PHONE_TO_PC = 15_875.0
        const val TONE_BASE_HZ = BAND_PC_TO_PHONE
        const val TONE_STEP_HZ = 125.0
        const val NUM_TONES = 12
        private const val DATA_TONES = 11
        private val CHECK_WEIGHTS = intArrayOf(1, 3, 7, 9, 1, 3)
        private const val WINDOW_MS = 40
        private const val HOP_MS = 10
        private const val MIN_RUN_HOPS = 3
        private const val SILENCE_HOPS = 7
        private const val DOMINANCE = 8.0f
        private const val SMOOTH_HOPS = 3
        private const val CONFIRMATIONS = 2

        fun toneHz(index: Int, base: Double = BAND_PC_TO_PHONE): Double = base + TONE_STEP_HZ * index

        fun checkDigit(d: IntArray): Int = d.indices.sumOf { d[it] * CHECK_WEIGHTS[it] } % 10

        /** Inverse tone mapping for the 7 data tones; null if invalid or the check digit fails. */
        fun tonesToCode(dataTones: List<Int>): String? {
            if (dataTones.size != 7) return null
            var prev = 0
            val symbols = IntArray(7)
            for ((i, t) in dataTones.withIndex()) {
                if (t !in 1..DATA_TONES) return null
                val v = t - 1
                val d = (v + DATA_TONES - prev - 1) % DATA_TONES
                if (d > 9) return null
                symbols[i] = d
                prev = v
            }
            val digits = symbols.copyOf(6)
            if (checkDigit(digits) != symbols[6]) return null
            return digits.joinToString("")
        }
    }

    private val win = sampleRate * WINDOW_MS / 1000
    private val hop = sampleRate * HOP_MS / 1000
    private val window = FloatArray(win) { (0.5 - 0.5 * cos(2 * PI * it / (win - 1))).toFloat() }
    private val coeffs = FloatArray(NUM_TONES) { (2 * cos(2 * PI * toneHz(it, baseHz) / sampleRate)).toFloat() }
    private val buf = FloatArray(win)
    private var filled = 0
    private val history = Array(SMOOTH_HOPS) { FloatArray(NUM_TONES) }
    private var histPos = 0
    private var cand = -1
    private var candHops = 0
    private var committed = -1
    private var silence = 0
    private val symbols = ArrayList<Int>()
    private var lastCode: String? = null
    private var repeats = 0

    /** Feeds samples in [-1, 1]; returns a code once it was decoded twice in a row. */
    fun push(samples: FloatArray, len: Int = samples.size): String? {
        var found: String? = null
        for (i in 0 until len) {
            buf[filled++] = samples[i]
            if (filled == win) {
                onLabel(classify())?.let { found = it }
                System.arraycopy(buf, hop, buf, 0, win - hop)
                filled = win - hop
            }
        }
        return found
    }

    /** 16-bit PCM convenience overload (AudioRecord ENCODING_PCM_16BIT). */
    fun push(pcm: ShortArray, len: Int): String? {
        val f = FloatArray(len) { pcm[it] / 32768f }
        return push(f, len)
    }

    private fun classify(): Int {
        val p = history[histPos]
        for (k in 0 until NUM_TONES) {
            val c = coeffs[k]
            var s1 = 0f
            var s2 = 0f
            for (i in 0 until win) {
                val s0 = buf[i] * window[i] + c * s1 - s2
                s2 = s1
                s1 = s0
            }
            p[k] = s1 * s1 + s2 * s2 - c * s1 * s2
        }
        histPos = (histPos + 1) % SMOOTH_HOPS
        val avg = FloatArray(NUM_TONES)
        for (h in history) for (k in 0 until NUM_TONES) avg[k] += h[k]
        var best = 0
        for (k in 1 until NUM_TONES) if (avg[k] > avg[best]) best = k
        val others = (0 until NUM_TONES).filter { it != best }.map { avg[it] }.sorted()
        val median = others[others.size / 2]
        val floor = 1e-10f * SMOOTH_HOPS * win.toFloat() * win.toFloat()
        return if (avg[best] > floor && avg[best] > DOMINANCE * maxOf(median, Float.MIN_VALUE)) best else -1
    }

    private fun onLabel(label: Int): String? {
        if (label < 0) {
            silence++
            if (silence >= SILENCE_HOPS) {
                symbols.clear()
                cand = -1
                candHops = 0
                committed = -1
            }
            return null
        }
        silence = 0
        if (cand == label) candHops++ else {
            cand = label
            candHops = 1
        }
        if (candHops >= MIN_RUN_HOPS && committed != label) {
            committed = label
            symbols.add(label)
            return tryFrame()
        }
        return null
    }

    private fun tryFrame(): String? {
        if (symbols.size > 64) symbols.subList(0, symbols.size - 8).clear()
        val n = symbols.size
        if (n < 7) return null
        val data = symbols.subList(n - 7, n)
        if (data.contains(0) || (n > 7 && symbols[n - 8] != 0)) return null
        val code = tonesToCode(data.toList())
        symbols.clear()
        if (code == null) return null
        if (code == lastCode) repeats++ else {
            lastCode = code
            repeats = 1
        }
        return if (repeats >= CONFIRMATIONS) code else null
    }
}
