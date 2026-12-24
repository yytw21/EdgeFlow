package com.edgeflow.app.ui

import android.Manifest
import android.app.AlertDialog
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.SurfaceTexture
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.os.VibrationEffect
import android.os.Vibrator
import android.view.Gravity
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AppCompatActivity
import com.edgeflow.app.audio_streamer.AudioCaptureStreamer
import com.edgeflow.app.audio_streamer.AudioPlaybackService
import com.edgeflow.app.camera_streamer.Camera2Streamer
import com.edgeflow.app.touchpad_airmouse.AirMouseEngine
import com.edgeflow.app.transport.EdgeFlowClient
import com.edgeflow.app.transport.EdgeFlowConnectionService
import com.edgeflow.app.transport.EdgeLinkCrypto
import kotlin.math.abs

class MainActivity : AppCompatActivity() {

    private lateinit var client: EdgeFlowClient
    private lateinit var airMouse: AirMouseEngine
    private lateinit var camStreamer: Camera2Streamer
    private lateinit var audioStreamer: AudioCaptureStreamer
    private lateinit var vibrator: Vibrator

    private var airMouseOn = false
    private var touchpadDpi = 1.55f
    private var inFullscreenKeyboard = false
    private var useHalfScreenKbd = false
    private var inFullscreenCamera = false
    private var inLandscapeTouchpad = false
    private var lastBackPressMs = 0L
    private lateinit var statusLine: TextView
    private var halfKbdInput: EditText? = null
    private var toggleHalfScreenKbd: (() -> Unit)? = null
    private val linkUi = android.os.Handler(android.os.Looper.getMainLooper())
    private var refreshLink: () -> Unit = {}
    private val linkTicker = object : Runnable {
        override fun run() {
            refreshLink()
            linkUi.postDelayed(this, 1000)
        }
    }
    private lateinit var kbdHintBanner: TextView
    private var openCameraViewfinder: (() -> Unit)? = null
    private var closeCameraViewfinder: (() -> Unit)? = null
    private var openLandscapeTouchpad: (() -> Unit)? = null
    private var backToFullKeyboard: (() -> Unit)? = null

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

    private fun pillBg(fillHex: String, radiusDp: Int, strokeHex: String? = null, strokeDp: Int = 1): GradientDrawable {
        return GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dp(radiusDp).toFloat()
            setColor(Color.parseColor(fillHex))
            if (strokeHex != null) setStroke(dp(strokeDp), Color.parseColor(strokeHex))
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.statusBarColor = Color.parseColor("#0B0D12")
        window.navigationBarColor = Color.parseColor("#0B0D12")
        touchpadDpi = getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE).getFloat("dpi", 1.55f)
        useHalfScreenKbd = getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE).getBoolean("half_kbd", false)

        client = EdgeFlowClient()
        airMouse = AirMouseEngine(this) { dx, dy -> client.sendHidMove(dx, dy) }
        camStreamer = Camera2Streamer(this, client)
        audioStreamer = AudioCaptureStreamer(client)
        AudioPlaybackService.start(this)
        EdgeFlowConnectionService.start(this)
        vibrator = getSystemService(Context.VIBRATOR_SERVICE) as Vibrator
        requestNeededPermissions()
        promptBatteryWhitelistIfNeeded()

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#0B0D12"))
            setPadding(dp(18), dp(40), dp(18), dp(20))
        }

        // Top Minimal Status Capsule
        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = pillBg("#151922", 20, "#22293A")
            setPadding(dp(16), dp(11), dp(16), dp(11))
        }
        val dot = View(this).apply {
            background = pillBg("#64748B", 10)
            layoutParams = LinearLayout.LayoutParams(dp(9), dp(9)).apply { marginEnd = dp(10) }
        }
        val brand = TextView(this).apply {
            text = "EdgeFlow"
            setTextColor(Color.parseColor("#F5F8FF"))
            textSize = 16f
            typeface = Typeface.DEFAULT_BOLD
            maxLines = 1
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        val ipChip = TextView(this).apply {
            text = "🔒 ${EdgeFlowConnectionService.localFingerprint(this@MainActivity)}"
            setTextColor(Color.parseColor("#94A3B8"))
            textSize = 12f
            background = pillBg("#1E2433", 12)
            setPadding(dp(10), dp(5), dp(10), dp(5))
            setOnClickListener { showTrustedPcsDialog() }
        }
        topBar.addView(dot); topBar.addView(brand); topBar.addView(ipChip)
        root.addView(topBar)

        // Connection status card: always shows whether a PC is connected (statusLine below is for
        // short-lived messages and gets overwritten by actions).
        val linkCard = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(16), dp(14), dp(14), dp(14))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { topMargin = dp(12) }
        }
        val linkDot = View(this).apply {
            layoutParams = LinearLayout.LayoutParams(dp(14), dp(14)).apply { marginEnd = dp(14) }
        }
        val linkTexts = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        val linkTitle = TextView(this).apply { textSize = 16f; typeface = Typeface.DEFAULT_BOLD; maxLines = 1; ellipsize = android.text.TextUtils.TruncateAt.END }
        val linkSub = TextView(this).apply { textSize = 12f; setPadding(0, dp(3), 0, 0) }
        linkTexts.addView(linkTitle); linkTexts.addView(linkSub)
        val linkAction = TextView(this).apply {
            text = "扫码连接"
            setTextColor(Color.WHITE)
            textSize = 13f
            typeface = Typeface.DEFAULT_BOLD
            background = pillBg("#2563EB", 14)
            setPadding(dp(14), dp(8), dp(14), dp(8))
            layoutParams = LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT
            ).apply { marginStart = dp(10) }
            setOnClickListener { startActivity(android.content.Intent(this@MainActivity, ScanPairActivity::class.java)) }
        }
        linkCard.addView(linkDot); linkCard.addView(linkTexts); linkCard.addView(linkAction)
        var lastConnected: Boolean? = null
        refreshLink = {
            val st = EdgeFlowConnectionService.linkStatus()
            val tierText = when (st.tier) { "L2" -> "原生光标 L2"; "L1" -> "兼容光标 L1"; else -> "基础模式 L0" }
            if (st.connected) {
                val secs = ((System.currentTimeMillis() - st.sinceMs) / 1000).coerceAtLeast(0)
                val dur = when {
                    secs < 60 -> "刚刚连接"
                    secs < 3600 -> "已连接 ${secs / 60} 分钟"
                    else -> "已连接 ${secs / 3600} 小时 ${secs % 3600 / 60} 分"
                }
                linkTitle.text = "已连接 · ${st.pcName}"
                linkSub.text = "端到端加密 · $tierText · $dur"
            } else {
                linkTitle.text = "未连接电脑"
                linkSub.text = "电脑打开 EdgeFlow 后会自动连接；新电脑请点「扫码连接」"
            }
            if (lastConnected != st.connected) {
                lastConnected = st.connected
                if (st.connected) {
                    linkCard.background = pillBg("#0E2A1B", 18, "#1F7A45")
                    linkDot.background = pillBg("#22C55E", 7, "#86EFAC", 2)
                    linkTitle.setTextColor(Color.parseColor("#4ADE80"))
                    linkSub.setTextColor(Color.parseColor("#9FC9B0"))
                    dot.background = pillBg("#22C55E", 10)
                    linkAction.visibility = View.GONE
                } else {
                    linkCard.background = pillBg("#2A200C", 18, "#8A5A12")
                    linkDot.background = pillBg("#F59E0B", 7, "#FCD34D", 2)
                    linkTitle.setTextColor(Color.parseColor("#FBBF24"))
                    linkSub.setTextColor(Color.parseColor("#CDB78E"))
                    dot.background = pillBg("#F59E0B", 10)
                    linkAction.visibility = View.VISIBLE
                }
            }
        }
        root.addView(linkCard)
        refreshLink()

        EdgeFlowConnectionService.onStatusChanged = { connected, pcName, _, _ ->
            runOnUiThread {
                refreshLink()
                statusLine.text = if (connected) "已连接到 $pcName" else "与电脑的连接已断开，等待自动重连…"
            }
        }

        statusLine = TextView(this).apply {
            text = "已就绪 · 120Hz 键鼠 / 摄像头 / 双向音频 / 通知互通"
            setTextColor(Color.parseColor("#7C8AA6"))
            textSize = 12f
            setPadding(dp(6), dp(10), dp(6), dp(8))
        }
        root.addView(statusLine)

        // Content Container (4 Clean Tabs: Mouse/Touchpad, Pure Fullscreen Keyboard, Media, Sync)
        val contentHost = FrameLayout(this).apply {
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f)
        }
        val tabHid = buildHidTab()
        val tabKbd = FullKeyboardView(
            context = this,
            client = client,
            onHaptic = { hapticClick() },
            onSwipeToLandscapeTouchpad = { openLandscapeTouchpad?.invoke() },
            onSwitchToHalfScreen = { toggleHalfScreenKbd?.invoke() }
        )
        val tabHalfKbd = buildHalfScreenKbdTab()
        client.onHostKeyState = { caps, zh, known ->
            runOnUiThread { tabKbd.syncHostKeyState(caps, zh, known) }
        }
        val tabMedia = buildMediaTab()
        val tabSync = buildSyncTab()
        tabKbd.visibility = View.GONE
        tabHalfKbd.visibility = View.GONE
        tabMedia.visibility = View.GONE
        tabSync.visibility = View.GONE
        contentHost.addView(tabHid)
        contentHost.addView(tabKbd)
        contentHost.addView(tabHalfKbd)
        contentHost.addView(tabMedia)
        contentHost.addView(tabSync)

        // Floating 3-second exit hint banner overlay for pure fullscreen keyboard mode
        kbdHintBanner = TextView(this).apply {
            text = "连续按两次返回键退出全键盘模式"
            textSize = 13f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            background = pillBg("#CC1E293B", 18, "#60A5FA")
            setPadding(dp(20), dp(10), dp(20), dp(10))
            visibility = View.GONE
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.CENTER_HORIZONTAL
            ).apply { topMargin = dp(14) }
        }
        contentHost.addView(kbdHintBanner)

        // Fullscreen Landscape Touchpad Overlay (triggered by bottom-left -> center swipe from FullKeyboard)
        val landscapeTouchpadOverlay = FrameLayout(this).apply {
            setBackgroundColor(Color.parseColor("#0B0D12"))
            visibility = View.GONE
            layoutParams = FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT)
        }
        val landscapePad = TouchpadView(this) { backToFullKeyboard?.invoke() }.apply {
            text = "横版触控鼠\n单指轻点 = 左键 · 右下角长按 / 双指轻点 = 右键 · 双击按住 = 拖拽\n双指滑动 = 滚轮 · 三指滑 = 切桌面 · 左下角划向中心 = 返回全键盘"
            layoutParams = FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT).apply {
                setMargins(dp(8), dp(8), dp(8), dp(8))
            }
        }
        landscapeTouchpadOverlay.addView(landscapePad)

        val lsDpiBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = pillBg("#CC1E2433", 16, "#2E3A54")
            setPadding(dp(8), dp(4), dp(8), dp(4))
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START
            ).apply { topMargin = dp(16); marginStart = dp(16) }
        }
        val lsDpiLabel = TextView(this).apply {
            text = String.format("DPI %.1fx", touchpadDpi)
            textSize = 12f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.parseColor("#CBD5E1"))
            setPadding(dp(6), 0, dp(6), 0)
        }
        fun lsDpiStep(sym: String, delta: Float) = TextView(this).apply {
            text = sym; gravity = Gravity.CENTER; textSize = 14f; typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE); background = pillBg("#2563EB", 10)
            layoutParams = LinearLayout.LayoutParams(dp(26), dp(26))
            setOnClickListener {
                touchpadDpi = (touchpadDpi + delta).coerceIn(0.6f, 4.0f)
                getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE).edit().putFloat("dpi", touchpadDpi).apply()
                lsDpiLabel.text = String.format("DPI %.1fx", touchpadDpi)
                hapticClick()
            }
        }
        lsDpiBar.addView(lsDpiStep("-", -0.25f))
        lsDpiBar.addView(lsDpiLabel)
        lsDpiBar.addView(lsDpiStep("+", 0.25f))
        landscapeTouchpadOverlay.addView(lsDpiBar)

        val lsBackHint = TextView(this).apply {
            text = "↗ 左下角划向中心：返回全键盘"
            textSize = 11.5f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.parseColor("#E0F2FE"))
            background = pillBg("#E61E3A6E", 10, "#38BDF8")
            setPadding(dp(12), dp(7), dp(12), dp(7))
            visibility = View.GONE
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM or Gravity.START
            ).apply { marginStart = dp(14); bottomMargin = dp(14) }
        }
        landscapeTouchpadOverlay.addView(lsBackHint)
        contentHost.addView(landscapeTouchpadOverlay)

        // Fullscreen Native Camera Viewfinder Overlay (just like built-in Camera app!)
        val camOverlay = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            visibility = View.GONE
            layoutParams = FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT)
        }
        val camTexture = TextureView(this).apply {
            layoutParams = FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT)
        }
        var camPreviewSurface: Surface? = null
        camTexture.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(st: SurfaceTexture, w: Int, h: Int) {
                camPreviewSurface = Surface(st)
                camStreamer.setPreviewSurface(camPreviewSurface)
                if (inFullscreenCamera && !camStreamer.isStreaming()) {
                    camStreamer.start()
                }
            }
            override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, w: Int, h: Int) {}
            override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
                camStreamer.setPreviewSurface(null)
                camPreviewSurface?.release()
                camPreviewSurface = null
                return true
            }
            override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
        }
        val pinchDetector = ScaleGestureDetector(this, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
            override fun onScale(detector: ScaleGestureDetector): Boolean {
                val nextZoom = camStreamer.getZoomRatio() * detector.scaleFactor
                camStreamer.setZoom(nextZoom)
                return true
            }
        })
        camTexture.setOnTouchListener { _, ev -> pinchDetector.onTouchEvent(ev); true }
        camOverlay.addView(camTexture)

        // Camera Top Controls (Rotate / Torch / Close)
        val camTopBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(16), dp(42), dp(16), dp(12))
            layoutParams = FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.TOP)
        }
        fun camPill(lbl: String, fill: String = "#99111827", onClick: () -> Unit) = TextView(this).apply {
            text = lbl; textSize = 13f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.WHITE)
            gravity = Gravity.CENTER; background = pillBg(fill, 18, "#44FFFFFF")
            setPadding(dp(14), dp(8), dp(14), dp(8))
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { marginEnd = dp(8) }
            setOnClickListener { onClick(); hapticClick() }
        }
        camTopBar.addView(camPill("旋转 90°") { camStreamer.rotate90() })
        camTopBar.addView(camPill("补光灯") { camStreamer.toggleTorch() })
        camTopBar.addView(View(this).apply { layoutParams = LinearLayout.LayoutParams(0, 1, 1f) })
        camTopBar.addView(camPill("关闭相机", "#CCDC2626") { closeCameraViewfinder?.invoke() })
        camOverlay.addView(camTopBar)

        // Camera Bottom Controls (0.6x / 1x / 2x / 3x / 5x + Flip Front/Back)
        val camBottomBar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(dp(16), dp(10), dp(16), dp(34))
            layoutParams = FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM)
        }
        val camZoomStrip = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            background = pillBg("#990F172A", 20, "#33FFFFFF")
            setPadding(dp(6), dp(4), dp(6), dp(4))
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { bottomMargin = dp(14) }
        }
        listOf(0.6f to "0.6x", 1.0f to "1x", 2.0f to "2x", 3.0f to "3x", 5.0f to "5x").forEach { (z, lbl) ->
            camZoomStrip.addView(TextView(this).apply {
                text = lbl; textSize = 12f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.WHITE)
                gravity = Gravity.CENTER; setPadding(dp(12), dp(6), dp(12), dp(6))
                setOnClickListener { camStreamer.setZoom(z); hapticClick() }
            })
        }
        camBottomBar.addView(camZoomStrip)
        camBottomBar.addView(camPill("翻转前/后置摄像头", "#CC2563EB") { camStreamer.switchFrontBack() })
        camOverlay.addView(camBottomBar)
        contentHost.addView(camOverlay)

        root.addView(contentHost)

        // Bottom 4-Tab Floating Capsule Navigation
        val navDock = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            background = pillBg("#151922", 26, "#22293A")
            setPadding(dp(6), dp(6), dp(6), dp(6))
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                topMargin = dp(10)
            }
        }
        val tabViews = listOf(tabHid, tabKbd, tabMedia, tabSync)
        val navLabels = listOf("触控鼠", "全键盘", "音视频", "互联")
        val navBtns = mutableListOf<TextView>()

        fun switchTab(idx: Int) {
            tabViews.forEachIndexed { ti, v -> v.visibility = if (ti == idx) View.VISIBLE else View.GONE }
            navBtns.forEachIndexed { bi, b ->
                b.background = pillBg(if (bi == idx) "#2563EB" else "#151922", 20)
                b.setTextColor(Color.parseColor(if (bi == idx) "#FFFFFF" else "#94A3B8"))
            }
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as android.view.inputmethod.InputMethodManager
            if (idx == 1 && useHalfScreenKbd) {
                tabKbd.visibility = View.GONE
                tabHalfKbd.visibility = View.VISIBLE
                inFullscreenKeyboard = false
                inLandscapeTouchpad = false
                landscapeTouchpadOverlay.visibility = View.GONE
                kbdHintBanner.visibility = View.GONE
                topBar.visibility = View.VISIBLE
                linkCard.visibility = View.GONE
                statusLine.visibility = View.GONE
                navDock.visibility = View.VISIBLE
                root.setPadding(dp(18), dp(36), dp(18), dp(12))
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                @Suppress("DEPRECATION")
                window.decorView.systemUiVisibility = View.SYSTEM_UI_FLAG_VISIBLE
                halfKbdInput?.post {
                    halfKbdInput?.requestFocus()
                    imm.showSoftInput(halfKbdInput, android.view.inputmethod.InputMethodManager.SHOW_IMPLICIT)
                }
            } else if (idx == 1) {
                tabHalfKbd.visibility = View.GONE
                halfKbdInput?.let { imm.hideSoftInputFromWindow(it.windowToken, 0) }
                // Enter TRUE pure fullscreen keyboard mode (ONLY keyboard on screen!)
                inFullscreenKeyboard = true
                lastBackPressMs = 0L
                topBar.visibility = View.GONE
                linkCard.visibility = View.GONE
                statusLine.visibility = View.GONE
                navDock.visibility = View.GONE
                root.setPadding(0, 0, 0, 0)
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                @Suppress("DEPRECATION")
                window.decorView.systemUiVisibility = (
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        or View.SYSTEM_UI_FLAG_FULLSCREEN
                        or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                )
                kbdHintBanner.text = "连续按两次返回退出 · 右上角可切换「半屏输入」"
                kbdHintBanner.visibility = View.VISIBLE
                kbdHintBanner.bringToFront()
                kbdHintBanner.removeCallbacks(null)
                kbdHintBanner.postDelayed({ kbdHintBanner.visibility = View.GONE }, 3000L)
                tabKbd.showCornerHints()
            } else {
                tabHalfKbd.visibility = View.GONE
                halfKbdInput?.let { imm.hideSoftInputFromWindow(it.windowToken, 0) }
                inFullscreenKeyboard = false
                inLandscapeTouchpad = false
                landscapeTouchpadOverlay.visibility = View.GONE
                kbdHintBanner.visibility = View.GONE
                topBar.visibility = View.VISIBLE
                linkCard.visibility = View.VISIBLE
                statusLine.visibility = View.VISIBLE
                navDock.visibility = View.VISIBLE
                root.setPadding(dp(18), dp(40), dp(18), dp(20))
                requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                @Suppress("DEPRECATION")
                window.decorView.systemUiVisibility = View.SYSTEM_UI_FLAG_VISIBLE
            }
        }
        toggleHalfScreenKbd = {
            useHalfScreenKbd = !useHalfScreenKbd
            getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE).edit().putBoolean("half_kbd", useHalfScreenKbd).apply()
            switchTab(1)
        }

        navLabels.forEachIndexed { idx, lbl ->
            val btn = TextView(this).apply {
                text = lbl
                gravity = Gravity.CENTER
                textSize = 13f
                typeface = Typeface.DEFAULT_BOLD
                setTextColor(Color.parseColor(if (idx == 0) "#FFFFFF" else "#94A3B8"))
                background = pillBg(if (idx == 0) "#2563EB" else "#151922", 20)
                layoutParams = LinearLayout.LayoutParams(0, dp(40), 1f).apply { marginStart = dp(3); marginEnd = dp(3) }
                setOnClickListener { switchTab(idx); hapticClick() }
            }
            navBtns.add(btn)
            navDock.addView(btn)
        }
        root.addView(navDock)

        openCameraViewfinder = {
            if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
                requestNeededPermissions()
                statusLine.text = "请先授予相机权限后再打开"
            } else {
                inFullscreenCamera = true
                topBar.visibility = View.GONE
                linkCard.visibility = View.GONE
                statusLine.visibility = View.GONE
                navDock.visibility = View.GONE
                root.setPadding(0, 0, 0, 0)
                camOverlay.visibility = View.VISIBLE
                camOverlay.bringToFront()
                if (camTexture.isAvailable) {
                    camPreviewSurface = Surface(camTexture.surfaceTexture)
                    camStreamer.setPreviewSurface(camPreviewSurface)
                    camStreamer.start()
                }
            }
        }
        closeCameraViewfinder = {
            inFullscreenCamera = false
            camStreamer.stop()
            camOverlay.visibility = View.GONE
            topBar.visibility = View.VISIBLE
            linkCard.visibility = View.VISIBLE
            statusLine.visibility = View.VISIBLE
            navDock.visibility = View.VISIBLE
            root.setPadding(dp(18), dp(40), dp(18), dp(20))
            statusLine.text = "无线摄像头已关闭"
        }

        openLandscapeTouchpad = {
            inLandscapeTouchpad = true
            lsDpiLabel.text = String.format("DPI %.1fx", touchpadDpi)
            tabKbd.visibility = View.GONE
            landscapeTouchpadOverlay.visibility = View.VISIBLE
            landscapeTouchpadOverlay.bringToFront()
            lsBackHint.visibility = View.VISIBLE
            lsBackHint.removeCallbacks(null)
            lsBackHint.postDelayed({ lsBackHint.visibility = View.GONE }, 3200L)
        }
        backToFullKeyboard = {
            inLandscapeTouchpad = false
            landscapeTouchpadOverlay.visibility = View.GONE
            tabKbd.visibility = View.VISIBLE
            tabKbd.showCornerHints()
        }

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (inFullscreenCamera) {
                    closeCameraViewfinder?.invoke()
                    hapticClick()
                } else if (inLandscapeTouchpad) {
                    val now = System.currentTimeMillis()
                    if (now - lastBackPressMs <= 1500L) {
                        switchTab(0)
                        hapticClick()
                    } else {
                        lastBackPressMs = now
                        kbdHintBanner.bringToFront()
                        kbdHintBanner.text = "再按一次返回退出横版触控鼠（左下角划向中心回全键盘）"
                        kbdHintBanner.visibility = View.VISIBLE
                        kbdHintBanner.postDelayed({ kbdHintBanner.visibility = View.GONE }, 1500L)
                    }
                } else if (inFullscreenKeyboard) {
                    if (tabKbd.isSymbolDrawerOpen()) {
                        tabKbd.closeSymbolDrawer()
                        hapticClick()
                        return
                    }
                    val now = System.currentTimeMillis()
                    if (now - lastBackPressMs <= 1500L) {
                        switchTab(0)
                        hapticClick()
                    } else {
                        lastBackPressMs = now
                        kbdHintBanner.bringToFront()
                        kbdHintBanner.text = "再按一次返回键退出全键盘"
                        kbdHintBanner.visibility = View.VISIBLE
                        kbdHintBanner.postDelayed({ kbdHintBanner.visibility = View.GONE }, 1500L)
                    }
                } else {
                    isEnabled = false
                    onBackPressedDispatcher.onBackPressed()
                }
            }
        })

        setContentView(root)
        EdgeFlowConnectionService.onCamCtrlReceived = { json -> runOnUiThread { handleCamCtrl(json) } }
        EdgeFlowConnectionService.onDropStatus = { msg -> runOnUiThread { statusLine.text = msg } }
    }

    private fun handleCamCtrl(json: String) {
        val cmd = try { org.json.JSONObject(json) } catch (_: Throwable) { return }
        when (cmd.optString("cmd")) {
            "center_stage" -> camStreamer.centerStageEnabled = cmd.optBoolean("enabled", false)
            "front_back" -> camStreamer.switchFrontBack()
            "switch_lens" -> camStreamer.switchLens()
            "rotate" -> camStreamer.rotate90()
            "zoom_in" -> camStreamer.setZoom(camStreamer.getZoomRatio() + 0.5f)
            "zoom_out" -> camStreamer.setZoom(camStreamer.getZoomRatio() - 0.5f)
            "zoom" -> cmd.optDouble("ratio", Double.NaN).takeIf { !it.isNaN() }?.let { camStreamer.setZoom(it.toFloat()) }
            "torch" -> camStreamer.toggleTorch()
        }
    }

    private fun buildHalfScreenKbdTab(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(0, dp(8), 0, dp(4))

        // Top header bar with one-tap switch back to Landscape Full Keyboard
        val hdr = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(4), 0, dp(4), dp(8))
        }
        hdr.addView(TextView(this@MainActivity).apply {
            text = "半屏输入 · 使用手机输入法打字到电脑"
            setTextColor(Color.parseColor("#94A3B8"))
            textSize = 12.5f
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        })
        hdr.addView(TextView(this@MainActivity).apply {
            text = "⌨ 键盘"
            setTextColor(Color.parseColor("#CBD5E1"))
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            background = pillBg("#1A2130", 14, "#2A344B")
            setPadding(dp(10), dp(6), dp(10), dp(6))
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                marginEnd = dp(6)
            }
            setOnClickListener {
                hapticClick()
                halfKbdInput?.let { inp ->
                    inp.requestFocus()
                    val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as android.view.inputmethod.InputMethodManager
                    imm.showSoftInput(inp, android.view.inputmethod.InputMethodManager.SHOW_IMPLICIT)
                }
            }
        })
        hdr.addView(TextView(this@MainActivity).apply {
            text = "⇄ 横屏全键盘"
            setTextColor(Color.parseColor("#E0F2FE"))
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            background = pillBg("#1E3A6E", 14, "#38BDF8")
            setPadding(dp(12), dp(6), dp(12), dp(6))
            setOnClickListener {
                hapticClick()
                toggleHalfScreenKbd?.invoke()
            }
        })
        addView(hdr)

        // Upper Touchpad area so user can point & click any PC input box without switching tabs
        val pad = TouchpadView(this@MainActivity).apply {
            text = "上方触控板 · 滑动移鼠标 / 轻点左键 / 双指滚动"
            textSize = 12f
            setTextColor(Color.parseColor("#475569"))
            gravity = Gravity.CENTER
            background = pillBg("#121620", 16, "#1E2636")
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f).apply {
                bottomMargin = dp(8)
            }
        }
        addView(pad)

        // Quick PC shortcut keys strip
        val quickScroll = android.widget.HorizontalScrollView(this@MainActivity).apply {
            isHorizontalScrollBarEnabled = false
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                bottomMargin = dp(8)
            }
        }
        val quickRow = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.HORIZONTAL }
        fun quickKey(lbl: String, onTap: () -> Unit) {
            quickRow.addView(TextView(this@MainActivity).apply {
                text = lbl
                setTextColor(Color.parseColor("#E2E8F0"))
                textSize = 12f
                typeface = Typeface.DEFAULT_BOLD
                gravity = Gravity.CENTER
                background = pillBg("#1A2130", 10, "#2A344B")
                setPadding(dp(12), dp(7), dp(12), dp(7))
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply {
                    marginEnd = dp(6)
                }
                setOnClickListener { onTap(); hapticClick() }
            })
        }
        quickKey("Esc") { client.sendKeyTap(0x1B) }
        quickKey("Tab") { client.sendKeyTap(0x09) }
        quickKey("⌫ 退格") { client.sendKeyTap(0x08) }
        quickKey("↵ 回车") { client.sendKeyTap(0x0D) }
        quickKey("Ctrl+C") { client.sendKey(0xA2, true); client.sendKeyTap(0x43); client.sendKey(0xA2, false) }
        quickKey("Ctrl+V") { client.sendKey(0xA2, true); client.sendKeyTap(0x56); client.sendKey(0xA2, false) }
        quickKey("Ctrl+A") { client.sendKey(0xA2, true); client.sendKeyTap(0x41); client.sendKey(0xA2, false) }
        quickKey("Win") { client.sendKeyTap(0x5B) }
        quickKey("←") { client.sendKeyTap(0x25) }
        quickKey("↑") { client.sendKeyTap(0x26) }
        quickKey("↓") { client.sendKeyTap(0x28) }
        quickKey("→") { client.sendKeyTap(0x27) }
        quickScroll.addView(quickRow)
        addView(quickScroll)

        // Hidden 1px IME bridge so the system keyboard stays active without any extra box on screen
        var flushingRealtime = false
        val input = object : EditText(this@MainActivity) {
            override fun onCreateInputConnection(outAttrs: android.view.inputmethod.EditorInfo): android.view.inputmethod.InputConnection? {
                val base = super.onCreateInputConnection(outAttrs) ?: return null
                return object : android.view.inputmethod.InputConnectionWrapper(base, true) {
                    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                        if (text.isNullOrEmpty() && beforeLength > 0) {
                            repeat(beforeLength) { client.sendKeyTap(0x08) }
                            return true
                        }
                        return super.deleteSurroundingText(beforeLength, afterLength)
                    }

                    override fun sendKeyEvent(event: android.view.KeyEvent): Boolean {
                        if (event.action == android.view.KeyEvent.ACTION_DOWN) {
                            when (event.keyCode) {
                                android.view.KeyEvent.KEYCODE_DEL -> if (text.isNullOrEmpty()) {
                                    client.sendKeyTap(0x08)
                                    return true
                                }
                                android.view.KeyEvent.KEYCODE_ENTER -> {
                                    client.sendKeyTap(0x0D)
                                    return true
                                }
                            }
                        }
                        return super.sendKeyEvent(event)
                    }
                }
            }
        }.apply {
            alpha = 0f
            background = null
            setPadding(0, 0, 0, 0)
            isCursorVisible = false
            imeOptions = android.view.inputmethod.EditorInfo.IME_ACTION_NONE
            inputType = android.text.InputType.TYPE_CLASS_TEXT or android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            layoutParams = LinearLayout.LayoutParams(1, 1)
        }
        halfKbdInput = input

        input.addTextChangedListener(object : android.text.TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) {}
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {}
            override fun afterTextChanged(s: android.text.Editable?) {
                if (flushingRealtime || s == null || s.isEmpty()) return
                if (android.view.inputmethod.BaseInputConnection.getComposingSpanStart(s) != -1) return
                val committed = s.toString()
                flushingRealtime = true
                s.clear()
                flushingRealtime = false
                for (ch in committed) {
                    if (ch == '\n') client.sendKeyTap(0x0D) else client.sendTextChar(ch)
                }
            }
        })

        input.setOnEditorActionListener { _, actionId, _ ->
            if (actionId == android.view.inputmethod.EditorInfo.IME_ACTION_SEND ||
                actionId == android.view.inputmethod.EditorInfo.IME_ACTION_DONE
            ) {
                client.sendKeyTap(0x0D)
                true
            } else {
                false
            }
        }

        addView(input)
    }

    private fun buildHidTab(): FrameLayout = FrameLayout(this).apply {
        val touchpad = TouchpadView(this@MainActivity).apply {
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT
            )
        }
        addView(touchpad)

        // Compact DPI adjustment capsule at top-left of Touchpad
        val dpiBar = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            background = pillBg("#1E2433", 16, "#2E3A54")
            setPadding(dp(8), dp(4), dp(8), dp(4))
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.START
            ).apply { topMargin = dp(12); marginStart = dp(12) }
        }
        val dpiLabel = TextView(this@MainActivity).apply {
            text = String.format("DPI %.1fx", touchpadDpi)
            textSize = 12f; typeface = Typeface.DEFAULT_BOLD; setTextColor(Color.parseColor("#CBD5E1"))
            setPadding(dp(6), 0, dp(6), 0)
        }
        fun dpiStepBtn(sym: String, delta: Float) = TextView(this@MainActivity).apply {
            text = sym; gravity = Gravity.CENTER; textSize = 14f; typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE); background = pillBg("#2563EB", 10)
            layoutParams = LinearLayout.LayoutParams(dp(26), dp(26))
            setOnClickListener {
                touchpadDpi = (touchpadDpi + delta).coerceIn(0.6f, 4.0f)
                getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE).edit().putFloat("dpi", touchpadDpi).apply()
                dpiLabel.text = String.format("DPI %.1fx", touchpadDpi)
                hapticClick()
            }
        }
        dpiBar.addView(dpiStepBtn("-", -0.25f))
        dpiBar.addView(dpiLabel)
        dpiBar.addView(dpiStepBtn("+", 0.25f))
        addView(dpiBar)

        // Top-right AirMouse Pill
        val airToggle = TextView(this@MainActivity).apply {
            text = "空中飞鼠"
            gravity = Gravity.CENTER
            textSize = 12f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.parseColor("#CBD5E1"))
            background = pillBg("#1E2433", 16, "#2E3A54")
            setPadding(dp(12), dp(8), dp(12), dp(8))
            layoutParams = FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP or Gravity.END
            ).apply { topMargin = dp(12); marginEnd = dp(12) }
            setOnClickListener {
                airMouseOn = !airMouseOn
                if (airMouseOn) airMouse.start() else airMouse.stop()
                background = pillBg(if (airMouseOn) "#2563EB" else "#1E2433", 16)
                setTextColor(Color.parseColor(if (airMouseOn) "#FFFFFF" else "#CBD5E1"))
                statusLine.text = if (airMouseOn) "6 轴 IMU 空中飞鼠已开启" else "空中飞鼠已关闭"
                hapticClick()
            }
        }
        addView(airToggle)
    }

    private fun buildMediaTab(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(0, dp(4), 0, 0)

        fun actionCard(title: String, sub: String, onClick: (TextView) -> Unit): LinearLayout {
            val card = LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                background = pillBg("#151922", 18, "#22293A")
                setPadding(dp(16), dp(16), dp(16), dp(16))
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { bottomMargin = dp(12) }
            }
            val left = LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.VERTICAL
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            }
            left.addView(TextView(this@MainActivity).apply { text = title; setTextColor(Color.WHITE); textSize = 15f; typeface = Typeface.DEFAULT_BOLD })
            left.addView(TextView(this@MainActivity).apply { text = sub; setTextColor(Color.parseColor("#8A98B3")); textSize = 12f; setPadding(0, dp(4), 0, 0) })
            val pill = TextView(this@MainActivity).apply {
                text = "开启"; gravity = Gravity.CENTER; textSize = 13f; typeface = Typeface.DEFAULT_BOLD
                setTextColor(Color.WHITE); background = pillBg("#1E2433", 14)
                setPadding(dp(16), dp(8), dp(16), dp(8))
                setOnClickListener { onClick(this); hapticClick() }
            }
            card.addView(left); card.addView(pill)
            return card
        }

        addView(actionCard("无线高清摄像头 (全屏相机取景)", "像自带相机一样取景，并同步画面至电脑") { _ ->
            openCameraViewfinder?.invoke()
        })

        // Front/Back + Rotate + Torch Row
        val camTools = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(42)).apply { bottomMargin = dp(10) }
        }
        listOf(
            "前/后摄" to {
                val front = camStreamer.switchFrontBack()
                statusLine.text = if (front) "已切换至前置摄像头" else "已切换至后置摄像头"
            },
            "旋转 90°" to {
                val deg = camStreamer.rotate90()
                statusLine.text = "摄像头画面旋转: ${deg}°"
            },
            "补光灯" to {
                val on = camStreamer.toggleTorch()
                statusLine.text = if (on) "补光灯已开启" else "补光灯已关闭"
            }
        ).forEachIndexed { i, (lbl, fn) ->
            camTools.addView(TextView(this@MainActivity).apply {
                text = lbl; gravity = Gravity.CENTER; textSize = 13f; setTextColor(Color.parseColor("#CBD5E1"))
                background = pillBg("#1A202E", 14, "#283247")
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1f).apply { if (i < 2) marginEnd = dp(6) }
                setOnClickListener { fn(); hapticClick() }
            })
        }
        addView(camTools)

        // Zoom Ratio Row (0.6x / 1x / 2x / 3x / 5x)
        val zoomRow = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.HORIZONTAL
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(38)).apply { bottomMargin = dp(14) }
        }
        listOf(0.6f to "0.6x", 1.0f to "1x", 2.0f to "2x", 3.0f to "3x", 5.0f to "5x").forEachIndexed { i, (z, lbl) ->
            zoomRow.addView(TextView(this@MainActivity).apply {
                text = lbl; gravity = Gravity.CENTER; textSize = 12f; typeface = Typeface.DEFAULT_BOLD
                setTextColor(Color.parseColor("#93C5FD"))
                background = pillBg("#151922", 12, "#22293A")
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, 1f).apply { if (i < 4) marginEnd = dp(5) }
                setOnClickListener {
                    val actual = camStreamer.setZoom(z)
                    statusLine.text = String.format("摄像头变焦倍率: %.1fx", actual)
                    hapticClick()
                }
            })
        }
        addView(zoomRow)

        addView(actionCard("手机麦克风 → 电脑/耳机", "48kHz 降噪麦低延迟回传电脑混音") { pill ->
            if (audioStreamer.isRunning()) {
                audioStreamer.stop(); pill.text = "开启"; pill.background = pillBg("#1E2433", 14)
                statusLine.text = "手机音频回传已关闭"
            } else {
                audioStreamer.start(); pill.text = "回传中"; pill.background = pillBg("#2563EB", 14)
                statusLine.text = "手机音频回传至电脑已开启"
            }
        })

        addView(actionCard("电脑声音 → 手机/蓝牙耳机", "前台服务保活 · 支持挂后台与熄屏持续播放") { pill ->
            if (AudioPlaybackService.isRunning()) {
                AudioPlaybackService.stop(this@MainActivity); pill.text = "已静音"; pill.background = pillBg("#1E2433", 14)
                statusLine.text = "手机接收电脑声音已暂停"
            } else {
                AudioPlaybackService.start(this@MainActivity); pill.text = "接收中"; pill.background = pillBg("#2563EB", 14)
                statusLine.text = "后台音频保活服务已开启"
            }
        }.also { card ->
            val pill = card.getChildAt(1) as? TextView
            pill?.text = "接收中"
            pill?.background = pillBg("#2563EB", 14)
        })
    }

    private fun buildSyncTab(): LinearLayout = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        val scroll = android.widget.ScrollView(this@MainActivity).apply {
            isVerticalScrollBarEnabled = false
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.MATCH_PARENT)
        }
        val inner = LinearLayout(this@MainActivity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, dp(4), 0, dp(12))
        }
        scroll.addView(inner)
        addView(scroll)

        fun syncCard(title: String, sub: String, btnText: String? = null, onClick: (TextView) -> Unit = {}): LinearLayout {
            val card = LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL
                background = pillBg("#151922", 18, "#22293A"); setPadding(dp(16), dp(18), dp(16), dp(18))
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { bottomMargin = dp(12) }
            }
            val left = LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.VERTICAL
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            }
            left.addView(TextView(this@MainActivity).apply { text = title; setTextColor(Color.WHITE); textSize = 15f; typeface = Typeface.DEFAULT_BOLD })
            left.addView(TextView(this@MainActivity).apply { text = sub; setTextColor(Color.parseColor("#8A98B3")); textSize = 12f; setPadding(0, dp(4), 0, 0) })
            card.addView(left)
            if (btnText == null) return card
            val btn = TextView(this@MainActivity).apply {
                text = btnText; gravity = Gravity.CENTER; textSize = 13f; typeface = Typeface.DEFAULT_BOLD
                setTextColor(Color.WHITE); background = pillBg("#2563EB", 14); setPadding(dp(14), dp(8), dp(14), dp(8))
                setOnClickListener { onClick(this); hapticClick() }
            }
            card.addView(btn)
            return card
        }

        inner.addView(syncCard("双端消息通知互通", "将手机消息即时推送至电脑通知面板", "发测试通知") {
            client.sendNotificationToPc("手机消息", "来自 ${Build.MODEL} 的实时通知互通测试")
            statusLine.text = "已向电脑推送实时通知"
        })

        val clipPrefs = getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE)
        fun clipLabel() = if (EdgeFlowConnectionService.clipboardSyncEnabled(this@MainActivity)) "自动同步 开" else "自动同步 关"
        inner.addView(syncCard(
            "双端剪贴板同步",
            "任一端复制，另一端直接粘贴。手机复制的内容在回到 EdgeFlow 或使用 EdgeFlow 键盘时发给电脑（系统限制）",
            clipLabel(),
        ) { btn ->
            val on = !EdgeFlowConnectionService.clipboardSyncEnabled(this@MainActivity)
            clipPrefs.edit().putBoolean(EdgeFlowConnectionService.PREF_CLIPBOARD_SYNC, on).apply()
            btn.text = clipLabel()
            btn.background = pillBg(if (on) "#2563EB" else "#334155", 14)
            statusLine.text = if (on) "已开启剪贴板自动同步" else "已关闭剪贴板自动同步"
        })

        inner.addView(syncCard("跨屏拖拽原片直投", "连接后，在电脑上把文件拖到屏幕边缘，原图会自动存入手机相册"))

        inner.addView(syncCard("增强控制（可选）", "不影响连接。开启后电脑能更顺手地控制这台手机", "设置") {
            showEnhancedControlDialog()
        })
    }

    /** Optional control upgrades (L1 cursor, keyboard IME, L2 wireless debugging), in one place. */
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // Android lets an app read the clipboard only while it has focus: this is when text copied
        // in another app reaches the PC.
        if (hasFocus) {
            fun trySyncClip() {
                EdgeFlowConnectionService.pushPhoneClipboard(this)?.let {
                    statusLine.text = "已自动同步剪贴板到电脑：${it.take(24)}"
                }
            }
            trySyncClip()
            linkUi.postDelayed({ trySyncClip() }, 180L)
        }
    }

    private fun showEnhancedControlDialog() {
        val prefs = getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE)
        val imeOn = try {
            val enabled = android.provider.Settings.Secure.getString(contentResolver, android.provider.Settings.Secure.ENABLED_INPUT_METHODS) ?: ""
            enabled.contains(packageName)
        } catch (_: Throwable) { false }
        val tier = EdgeFlowConnectionService.currentHidTier()
        val autoAdb = prefs.getBoolean(EdgeFlowConnectionService.PREF_AUTO_ADB_WIFI, false)
        fun mark(on: Boolean) = if (on) "✅ 已开启" else "未开启"
        fun item(title: String, sub: String): CharSequence {
            val sb = android.text.SpannableStringBuilder(title).append("\n").append(sub)
            sb.setSpan(android.text.style.StyleSpan(Typeface.BOLD), 0, title.length, 0)
            val from = title.length + 1
            sb.setSpan(android.text.style.RelativeSizeSpan(0.8f), from, sb.length, 0)
            sb.setSpan(android.text.style.ForegroundColorSpan(Color.parseColor("#9AA6BD")), from, sb.length, 0)
            return sb
        }
        val items = arrayOf(
            item("悬浮光标（L1）· ${mark(EdgeFlowConnectionService.isAccessibilityActive)}", "开启 EdgeFlow 无障碍服务后显示鼠标指针"),
            item("电脑键盘打字 · ${mark(imeOn)}", "启用 EdgeFlow 输入法，接收电脑键盘输入"),
            item("原生光标（L2）· ${mark(tier == "L2")}", "电脑点「无线扫码激活 L2」，再在 开发者选项 → 无线调试 → 使用二维码配对设备 中扫码"),
            item("自动保持无线调试 · ${if (autoAdb) "开" else "关"}", "无线调试被系统关掉时自动重开；会扩大攻击面，默认关闭"),
        )
        AlertDialog.Builder(this)
            .setTitle("增强控制（可选）")
            .setItems(items) { _, which ->
                fun open(action: String) = try { startActivity(android.content.Intent(action)) } catch (_: Throwable) {
                    try { startActivity(android.content.Intent(android.provider.Settings.ACTION_SETTINGS)) } catch (_: Throwable) {}
                }
                when (which) {
                    0 -> open(android.provider.Settings.ACTION_ACCESSIBILITY_SETTINGS)
                    1 -> open(android.provider.Settings.ACTION_INPUT_METHOD_SETTINGS)
                    2 -> open(android.provider.Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS)
                    3 -> {
                        prefs.edit().putBoolean(EdgeFlowConnectionService.PREF_AUTO_ADB_WIFI, !autoAdb).apply()
                        statusLine.text = if (!autoAdb) "已开启自动保持无线调试" else "已关闭自动保持无线调试"
                    }
                }
            }
            .setNegativeButton("关闭", null)
            .show()
    }

    private fun showTrustedPcsDialog() {
        val pcs = EdgeLinkCrypto.trustedPcs(this)
        val fp = EdgeFlowConnectionService.localFingerprint(this)
        if (pcs.isEmpty()) {
            AlertDialog.Builder(this)
                .setTitle("设备信任")
                .setMessage("本机密钥指纹：$fp\n\n还没有受信任的电脑。点主页的「扫码连接」，扫描电脑 EdgeFlow「扫码连接手机」显示的二维码，再在电脑上点「确认设备」即可。")
                .setPositiveButton("好", null)
                .show()
            return
        }
        val labels = pcs.map { "${it.name}  (${EdgeLinkCrypto.fingerprint(EdgeLinkCrypto.hexToKey32(it.staticPubHex) ?: ByteArray(32))})" }
        AlertDialog.Builder(this)
            .setTitle("受信任的电脑 · 点击移除")
            .setItems(labels.toTypedArray()) { _, which ->
                val pc = pcs[which]
                AlertDialog.Builder(this)
                    .setMessage("移除对 ${pc.name} 的信任？下次连接需重新扫码配对。")
                    .setPositiveButton("移除") { _, _ ->
                        EdgeLinkCrypto.forgetTrusted(this, pc.deviceId)
                        statusLine.text = "已移除 ${pc.name} 的信任"
                    }
                    .setNegativeButton("取消", null)
                    .show()
            }
            .setNegativeButton("关闭", null)
            .show()
    }

    private fun hapticClick() {
        if (Build.VERSION.SDK_INT >= 29) {
            vibrator.vibrate(VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK))
        }
    }

    private fun promptBatteryWhitelistIfNeeded() {
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as android.os.PowerManager
            if (!pm.isIgnoringBatteryOptimizations(packageName)) {
                val prefs = getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE)
                if (!prefs.getBoolean("battery_prompted", false)) {
                    prefs.edit().putBoolean("battery_prompted", true).apply()
                    val intent = android.content.Intent(
                        android.provider.Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                        android.net.Uri.parse("package:$packageName")
                    )
                    startActivity(intent)
                }
            }
        } catch (_: Throwable) {}
    }

    private fun requestNeededPermissions() {
        val perms = mutableListOf(Manifest.permission.CAMERA, Manifest.permission.RECORD_AUDIO)
        if (Build.VERSION.SDK_INT >= 33) perms.add(Manifest.permission.POST_NOTIFICATIONS)
        val missing = perms.filter { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }
        if (missing.isNotEmpty()) requestPermissions(missing.toTypedArray(), 100)
    }

    override fun onResume() {
        super.onResume()
        EdgeFlowConnectionService.onUiForegroundChanged(this, true)
        linkUi.removeCallbacks(linkTicker)
        linkUi.post(linkTicker)
    }

    override fun onPause() {
        linkUi.removeCallbacks(linkTicker)
        EdgeFlowConnectionService.onUiForegroundChanged(this, false)
        super.onPause()
    }

    override fun onDestroy() {
        EdgeFlowConnectionService.onCamCtrlReceived = null
        EdgeFlowConnectionService.onDropStatus = null
        airMouse.stop()
        camStreamer.stop()
        audioStreamer.stop()
        client.close()
        super.onDestroy()
    }

    inner class TouchpadView(
        ctx: Context,
        private val onBottomLeftSwipeToCenter: (() -> Unit)? = null
    ) : TextView(ctx) {
        private var lastX = 0f; private var lastY = 0f; private var downTime = 0L
        private var lastTapUpTime = 0L
        private var isDragging = false
        private var rightClickFired = false
        private var blSwipeActive = false; private var blStartX = 0f; private var blStartY = 0f
        private var movedDist = 0f; private var maxPointers = 0
        private var threeStartX = 0f; private var threeStartY = 0f; private var gestureFired = false

        private val bottomRightLongPress = Runnable {
            if (!isDragging && maxPointers == 1 && movedDist < 24f) {
                rightClickFired = true
                client.sendHidButton(2, true)
                client.sendHidButton(2, false)
                hapticClick()
            }
        }

        init {
            text = "触控鼠\n单指轻点 = 左键 · 右下角长按 / 双指轻点 = 右键\n双击按住 = 拖拽 · 双指滑动 = 滚轮 · 三指滑 = 切桌面"
            textSize = 13f
            setLineSpacing(dp(7).toFloat(), 1f)
            setTextColor(Color.parseColor("#5C6880"))
            gravity = Gravity.CENTER
            background = pillBg("#131720", 22, "#202736")
        }

        override fun onTouchEvent(event: MotionEvent): Boolean {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    lastX = event.x; lastY = event.y; downTime = event.eventTime
                    movedDist = 0f; maxPointers = 1; gestureFired = false; rightClickFired = false
                    blSwipeActive = onBottomLeftSwipeToCenter != null && width > 0 && height > 0 &&
                        event.x <= width * 0.22f && event.y >= height * 0.65f
                    blStartX = event.x; blStartY = event.y
                    removeCallbacks(bottomRightLongPress)
                    // Double-tap-and-hold starts native Left-Button Drag!
                    if (event.eventTime - lastTapUpTime <= 260L) {
                        isDragging = true
                        client.sendHidButton(1, true)
                        hapticClick()
                    } else if (width > 0 && height > 0 && event.x >= width * 0.65f && event.y >= height * 0.72f) {
                        // Bottom-right corner long-press (320ms) triggers Right Click!
                        postDelayed(bottomRightLongPress, 320L)
                    }
                }
                MotionEvent.ACTION_POINTER_DOWN -> {
                    removeCallbacks(bottomRightLongPress)
                    maxPointers = maxOf(maxPointers, event.pointerCount)
                    if (event.pointerCount == 3) { threeStartX = event.x; threeStartY = event.y }
                }
                MotionEvent.ACTION_MOVE -> {
                    when (event.pointerCount) {
                        1 -> if (maxPointers == 1 && !rightClickFired && !gestureFired) {
                            if (blSwipeActive) {
                                val totalDx = event.x - blStartX
                                val totalDy = event.y - blStartY
                                if (totalDx > dp(46) && totalDy < -dp(26)) {
                                    blSwipeActive = false
                                    gestureFired = true
                                    removeCallbacks(bottomRightLongPress)
                                    hapticClick()
                                    onBottomLeftSwipeToCenter?.invoke()
                                    return true
                                }
                            }
                            var sumDx = 0f
                            var sumDy = 0f
                            for (h in 0 until event.historySize) {
                                val hx = event.getHistoricalX(0, h); val hy = event.getHistoricalY(0, h)
                                sumDx += (hx - lastX) * touchpadDpi
                                sumDy += (hy - lastY) * touchpadDpi
                                lastX = hx; lastY = hy
                            }
                            sumDx += (event.x - lastX) * touchpadDpi
                            sumDy += (event.y - lastY) * touchpadDpi
                            lastX = event.x; lastY = event.y
                            movedDist += abs(sumDx) + abs(sumDy)
                            if (movedDist >= 24f) removeCallbacks(bottomRightLongPress)
                            if (abs(sumDx) > 0.01f || abs(sumDy) > 0.01f) {
                                client.sendHidMove(sumDx, sumDy)
                            }
                        }
                        2 -> {
                            val dx = (event.x - lastX) * 1.4f
                            val dy = (event.y - lastY) * 1.4f
                            movedDist += abs(dx) + abs(dy)
                            if (abs(dx) > 0.5f || abs(dy) > 0.5f) {
                                client.sendHidScroll(-dx, dy)
                            }
                            lastX = event.x; lastY = event.y
                        }
                        3 -> if (!gestureFired) {
                            val dx = event.x - threeStartX; val dy = event.y - threeStartY
                            if (abs(dx) > 120f) { client.sendHidGesture(if (dx > 0) 2 else 1); hapticClick(); gestureFired = true }
                            else if (dy < -120f) { client.sendHidGesture(3); hapticClick(); gestureFired = true }
                        }
                    }
                }
                MotionEvent.ACTION_UP -> {
                    blSwipeActive = false
                    removeCallbacks(bottomRightLongPress)
                    if (isDragging) {
                        isDragging = false
                        client.sendHidButton(1, false)
                    } else if (!rightClickFired && movedDist < 22f && (event.eventTime - downTime) < 250L) {
                        if (maxPointers == 1) {
                            client.sendHidButton(1, true); client.sendHidButton(1, false)
                            lastTapUpTime = event.eventTime
                            hapticClick()
                        } else if (maxPointers == 2) {
                            client.sendHidButton(2, true); client.sendHidButton(2, false)
                            hapticClick()
                        }
                    }
                }
                MotionEvent.ACTION_CANCEL -> {
                    blSwipeActive = false
                    removeCallbacks(bottomRightLongPress)
                    if (isDragging) {
                        isDragging = false
                        client.sendHidButton(1, false)
                    }
                }
            }
            return true
        }
    }
}
