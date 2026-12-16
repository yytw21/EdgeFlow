package com.edgeflow.app.l1

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import com.edgeflow.app.transport.EdgeFlowConnectionService
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * L1 Developer-Options-Free Accessibility Service:
 * Renders a hardware-accelerated TYPE_ACCESSIBILITY_OVERLAY mouse arrow with 0ms move latency
 * and dispatches GestureDescription clicks/drags/scrolls.
 */
class EdgeFlowAccessibilityService : AccessibilityService() {

    private var wm: WindowManager? = null
    private var cursorView: CursorOverlayView? = null
    private var cursorLp: WindowManager.LayoutParams? = null
    private val mainHandler = Handler(Looper.getMainLooper())

    private var dragDownX = 0f
    private var dragDownY = 0f
    private var dragDownTime = 0L
    private var isLeftDown = false

    override fun onServiceConnected() {
        super.onServiceConnected()
        EdgeFlowConnectionService.isAccessibilityActive = true
        EdgeFlowConnectionService.onL1HidPacket = { pkt -> handleForwardHid(pkt) }
        mainHandler.post { setupOverlayCursor() }
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}
    override fun onInterrupt() {}

    override fun onDestroy() {
        EdgeFlowConnectionService.isAccessibilityActive = false
        EdgeFlowConnectionService.onL1HidPacket = null
        mainHandler.post {
            try { cursorView?.let { wm?.removeView(it) } } catch (_: Throwable) {}
            cursorView = null
        }
        super.onDestroy()
    }

    private fun setupOverlayCursor() {
        if (cursorView != null) return
        val windowMgr = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        wm = windowMgr
        val view = CursorOverlayView(this)
        val lp = WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            PixelFormat.TRANSLUCENT
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            x = 0
            y = 0
            width = 64
            height = 64
        }
        cursorLp = lp
        cursorView = view
        view.visibility = View.GONE
        try {
            windowMgr.addView(view, lp)
        } catch (_: Throwable) {}
    }

    private fun handleForwardHid(pkt: ByteArray) {
        if (pkt.isEmpty()) return
        val type = pkt[0].toInt() and 0xFF
        if (type == 0x03 && pkt.size >= 18) {
            val bb = ByteBuffer.wrap(pkt).order(ByteOrder.BIG_ENDIAN)
            bb.get() // 0x03
            val action = bb.get().toInt() and 0xFF
            val x = (bb.short.toInt() and 0xFFFF).toFloat()
            val y = (bb.short.toInt() and 0xFFFF).toFloat()
            val btnState = bb.get().toInt() and 0xFF
            val actionBtn = bb.get().toInt() and 0xFF
            val scrollV = bb.short.toInt()
            val scrollH = bb.short.toInt()

            mainHandler.post {
                when (action) {
                    0, 2 -> moveOverlayCursor(x, y, visible = true)
                    5 -> moveOverlayCursor(x, y, visible = false)
                    1 -> { // DOWN
                        moveOverlayCursor(x, y, visible = true)
                        if (actionBtn == 2) {
                            performGlobalAction(GLOBAL_ACTION_BACK)
                        } else if (actionBtn == 4) {
                            performGlobalAction(GLOBAL_ACTION_HOME)
                        } else {
                            isLeftDown = true
                            dragDownX = x
                            dragDownY = y
                            dragDownTime = System.currentTimeMillis()
                        }
                    }
                    3 -> { // UP
                        moveOverlayCursor(x, y, visible = true)
                        if (isLeftDown && (btnState and 1) == 0) {
                            isLeftDown = false
                            val dur = (System.currentTimeMillis() - dragDownTime).coerceIn(25L, 600L)
                            dispatchTapOrDrag(dragDownX, dragDownY, x, y, dur)
                        }
                    }
                    4 -> { // SCROLL
                        val dy = if (scrollV != 0) (-scrollV * 1.8f).coerceIn(-400f, 400f) else 0f
                        val dx = if (scrollH != 0) (scrollH * 1.8f).coerceIn(-400f, 400f) else 0f
                        if (dx != 0f || dy != 0f) {
                            dispatchTapOrDrag(x, y, (x + dx).coerceAtLeast(1f), (y + dy).coerceAtLeast(1f), 90L)
                        }
                    }
                }
            }
        } else if (type == 0x04 && pkt.size >= 10) {
            val bb = ByteBuffer.wrap(pkt).order(ByteOrder.BIG_ENDIAN)
            bb.get() // 0x04
            val action = bb.get().toInt() and 0xFF
            val keyCode = bb.short.toInt() and 0xFFFF
            bb.short // scan
            val meta = bb.short.toInt() and 0xFFFF
            EdgeFlowImeService.dispatchForwardKey(action, keyCode, meta)
        }
    }

    private fun moveOverlayCursor(x: Float, y: Float, visible: Boolean) {
        val view = cursorView ?: return
        val lp = cursorLp ?: return
        if (visible) {
            if (view.visibility != View.VISIBLE) view.visibility = View.VISIBLE
            lp.x = x.toInt()
            lp.y = y.toInt()
            try { wm?.updateViewLayout(view, lp) } catch (_: Throwable) {}
        } else {
            if (view.visibility != View.GONE) view.visibility = View.GONE
        }
    }

    private fun dispatchTapOrDrag(x1: Float, y1: Float, x2: Float, y2: Float, durationMs: Long) {
        val path = Path().apply {
            moveTo(x1.coerceAtLeast(0f), y1.coerceAtLeast(0f))
            if (kotlin.math.abs(x2 - x1) > 4f || kotlin.math.abs(y2 - y1) > 4f) {
                lineTo(x2.coerceAtLeast(0f), y2.coerceAtLeast(0f))
            }
        }
        val stroke = GestureDescription.StrokeDescription(path, 0L, durationMs)
        val gesture = GestureDescription.Builder().addStroke(stroke).build()
        dispatchGesture(gesture, null, null)
    }

    private class CursorOverlayView(ctx: Context) : View(ctx) {
        private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = Color.WHITE
            style = Paint.Style.FILL
        }
        private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = Color.parseColor("#0F172A")
            style = Paint.Style.STROKE
            strokeWidth = 3.2f
            strokeJoin = Paint.Join.ROUND
        }
        private val arrowPath = Path().apply {
            moveTo(2f, 2f)
            lineTo(2f, 38f)
            lineTo(12f, 29f)
            lineTo(19f, 44f)
            lineTo(24f, 41f)
            lineTo(17f, 26f)
            lineTo(29f, 26f)
            close()
        }

        override fun onDraw(canvas: Canvas) {
            canvas.drawPath(arrowPath, fillPaint)
            canvas.drawPath(arrowPath, strokePaint)
        }
    }
}
