package com.edgeflow.app.camera_streamer

import android.graphics.Rect
import android.hardware.camera2.params.Face

/**
 * Second-order damped smooth virtual gimbal (Center Stage) driven by Camera2 ISP hardware face metadata.
 */
class KalmanCenterStage(private val sensorArray: Rect) {
    private var cx = sensorArray.exactCenterX()
    private var cy = sensorArray.exactCenterY()
    private var cw = sensorArray.width().toFloat()
    private var ch = sensorArray.height().toFloat()

    private var vx = 0f
    private var vy = 0f
    private val stiffness = 0.14f
    private val damping = 0.72f

    fun update(faces: Array<Face>?): Rect {
        val targetCx: Float
        val targetCy: Float
        val targetScale: Float

        if (!faces.isNullOrEmpty()) {
            val primary = faces.maxByOrNull { it.bounds.width() * it.bounds.height() }!!
            targetCx = primary.bounds.exactCenterX()
            targetCy = primary.bounds.exactCenterY()
            val faceRatio = primary.bounds.width().toFloat() / sensorArray.width().coerceAtLeast(1)
            targetScale = (faceRatio * 3.8f).coerceIn(0.45f, 1.0f)
        } else {
            targetCx = sensorArray.exactCenterX()
            targetCy = sensorArray.exactCenterY()
            targetScale = 1.0f
        }

        vx = (vx + (targetCx - cx) * stiffness) * damping
        vy = (vy + (targetCy - cy) * stiffness) * damping
        cx += vx
        cy += vy

        val desiredW = sensorArray.width() * targetScale
        val desiredH = sensorArray.height() * targetScale
        cw += (desiredW - cw) * 0.10f
        ch += (desiredH - ch) * 0.10f

        val halfW = (cw / 2f).toInt().coerceAtLeast(160)
        val halfH = (ch / 2f).toInt().coerceAtLeast(120)
        val left = (cx.toInt() - halfW).coerceIn(0, (sensorArray.width() - halfW * 2).coerceAtLeast(0))
        val top = (cy.toInt() - halfH).coerceIn(0, (sensorArray.height() - halfH * 2).coerceAtLeast(0))
        return Rect(left, top, (left + halfW * 2).coerceAtMost(sensorArray.width()), (top + halfH * 2).coerceAtMost(sensorArray.height()))
    }
}
