package com.edgeflow.app.touchpad_airmouse

import kotlin.math.PI
import kotlin.math.abs

/**
 * 1€ Filter (Casiez et al., CHI 2012):
 * Adaptive low-pass filter where cutoff frequency scales linearly with signal speed:
 *   fc = fc_min + beta * |d_x / dt|
 */
class OneEuroFilter(
    private val minCutoff: Double = 1.2,
    private val beta: Double = 0.08,
    private val dCutoff: Double = 1.0
) {
    private var prevX: Double? = null
    private var prevDx: Double = 0.0
    private var prevTimeNs: Long = 0L

    private fun alpha(cutoff: Double, dtSec: Double): Double {
        val tau = 1.0 / (2.0 * PI * cutoff)
        return 1.0 / (1.0 + tau / dtSec)
    }

    fun filter(x: Double, timestampNs: Long): Double {
        val lastX = prevX
        if (lastX == null || prevTimeNs == 0L) {
            prevX = x
            prevDx = 0.0
            prevTimeNs = timestampNs
            return x
        }
        val dtSec = ((timestampNs - prevTimeNs) / 1_000_000_000.0).coerceIn(1e-4, 0.2)
        prevTimeNs = timestampNs

        val dx = (x - lastX) / dtSec
        val aD = alpha(dCutoff, dtSec)
        val edx = aD * dx + (1.0 - aD) * prevDx
        prevDx = edx

        val cutoff = minCutoff + beta * abs(edx)
        val a = alpha(cutoff, dtSec)
        val filtered = a * x + (1.0 - a) * lastX
        prevX = filtered
        return filtered
    }

    fun reset() {
        prevX = null
        prevDx = 0.0
        prevTimeNs = 0L
    }
}
