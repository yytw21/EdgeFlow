package com.edgeflow.app.touchpad_airmouse

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.sin

class AirMouseEngine(
    context: Context,
    private val onDelta: (dx: Float, dy: Float) -> Unit
) : SensorEventListener {

    private val sensorManager = context.getSystemService(Context.SENSOR_SERVICE) as SensorManager
    private val gyroSensor = sensorManager.getDefaultSensor(Sensor.TYPE_GYROSCOPE)
    private val gravitySensor = sensorManager.getDefaultSensor(Sensor.TYPE_GRAVITY)
        ?: sensorManager.getDefaultSensor(Sensor.TYPE_ACCELEROMETER)

    private val filterX = OneEuroFilter(minCutoff = 1.5, beta = 0.12)
    private val filterY = OneEuroFilter(minCutoff = 1.5, beta = 0.12)

    private var rollRad: Double = 0.0
    private var active = false
    var gain: Double = 26.0

    fun start() {
        if (active) return
        active = true
        filterX.reset()
        filterY.reset()
        gyroSensor?.let {
            try {
                sensorManager.registerListener(this, it, SensorManager.SENSOR_DELAY_FASTEST)
            } catch (_: SecurityException) {
                sensorManager.registerListener(this, it, SensorManager.SENSOR_DELAY_GAME)
            }
        }
        gravitySensor?.let { sensorManager.registerListener(this, it, SensorManager.SENSOR_DELAY_GAME) }
    }

    fun stop() {
        if (!active) return
        active = false
        sensorManager.unregisterListener(this)
    }

    override fun onSensorChanged(event: SensorEvent) {
        if (!active) return
        when (event.sensor.type) {
            Sensor.TYPE_GRAVITY, Sensor.TYPE_ACCELEROMETER -> {
                val gx = event.values[0].toDouble()
                val gy = event.values[1].toDouble()
                rollRad = atan2(gx, gy)
            }
            Sensor.TYPE_GYROSCOPE -> {
                val wx = event.values[0].toDouble() // pitch rate
                val wz = event.values[2].toDouble() // yaw rate
                // Roll-axis gravity decoupling rotation matrix
                val c = cos(rollRad)
                val s = sin(rollRad)
                val rawDx = c * (-wz) - s * (-wx)
                val rawDy = s * (-wz) + c * (-wx)

                val fx = filterX.filter(rawDx, event.timestamp) * gain
                val fy = filterY.filter(rawDy, event.timestamp) * gain
                if (kotlin.math.abs(fx) > 0.05 || kotlin.math.abs(fy) > 0.05) {
                    onDelta(fx.toFloat(), fy.toFloat())
                }
            }
        }
    }

    override fun onAccuracyChanged(sensor: Sensor?, accuracy: Int) {}
}
