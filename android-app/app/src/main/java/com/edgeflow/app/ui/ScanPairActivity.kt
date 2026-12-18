package com.edgeflow.app.ui

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.ImageFormat
import android.graphics.SurfaceTexture
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.ImageReader
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Size
import android.view.Gravity
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import com.edgeflow.app.pairing.ScanTicket
import com.edgeflow.app.transport.EdgeFlowConnectionService
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import java.util.concurrent.atomic.AtomicBoolean

/**
 * 「扫码连接电脑」: scans the QR code the PC shows (「扫码连接手机」), joins the PC hotspot if
 * needed, and completes pairing. The PC user only has to click 「确认设备」.
 */
class ScanPairActivity : Activity() {

    private val ui = Handler(Looper.getMainLooper())
    private lateinit var preview: TextureView
    private lateinit var title: TextView
    private lateinit var status: TextView
    private lateinit var actionBtn: Button

    private var camThread: HandlerThread? = null
    private var camHandler: Handler? = null
    private var camera: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var reader: ImageReader? = null
    private val decoding = AtomicBoolean(false)
    private val done = AtomicBoolean(false)
    private val zxing = MultiFormatReader().apply {
        setHints(mapOf(
            DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
            DecodeHintType.TRY_HARDER to true,
        ))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#0B0E14"))
            setPadding(dp(20), dp(36), dp(20), dp(24))
        }
        title = TextView(this).apply {
            text = "扫码连接电脑"
            textSize = 20f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
        }
        root.addView(title)
        root.addView(TextView(this).apply {
            text = "在电脑 EdgeFlow 上点击「扫码连接手机」，然后对准屏幕上的二维码。"
            textSize = 13f
            setTextColor(Color.parseColor("#94A3B8"))
            setPadding(0, dp(6), 0, dp(14))
        })
        preview = TextureView(this).apply {
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(360))
        }
        root.addView(preview)
        status = TextView(this).apply {
            textSize = 15f
            setTextColor(Color.parseColor("#E2E8F0"))
            setPadding(0, dp(18), 0, dp(18))
            gravity = Gravity.CENTER
        }
        root.addView(status)
        actionBtn = Button(this).apply {
            text = "取消"
            setTextColor(Color.WHITE)
            background = GradientDrawable().apply { cornerRadius = dp(12).toFloat(); setColor(Color.parseColor("#1E2433")) }
            setOnClickListener { finish() }
        }
        root.addView(actionBtn)
        setContentView(root)

        EdgeFlowConnectionService.start(this)

        // Debuggable builds accept the QR text directly, for automated device tests.
        val injected = intent.getStringExtra("payload")
        if (injected != null && (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0) {
            preview.visibility = View.GONE
            ui.post { onDecoded(injected) }
            return
        }
        if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            startCameraWhenReady()
        } else {
            status.text = "需要摄像头权限来扫描二维码"
            requestPermissions(arrayOf(Manifest.permission.CAMERA), 51)
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == 51 && grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED) {
            startCameraWhenReady()
        } else if (requestCode == 51) {
            status.text = "没有摄像头权限，无法扫码。可在电脑「刷新连接设备」后用验证码配对。"
        }
    }

    // -------------------------------------------------------------------------------------
    // Camera + QR decoding
    // -------------------------------------------------------------------------------------

    private fun startCameraWhenReady() {
        status.text = "正在对准二维码…"
        if (preview.isAvailable) openCamera() else preview.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(st: SurfaceTexture, w: Int, h: Int) = openCamera()
            override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, w: Int, h: Int) {}
            override fun onSurfaceTextureDestroyed(st: SurfaceTexture) = true
            override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
        }
    }

    @SuppressLint("MissingPermission")
    private fun openCamera() {
        val cm = getSystemService(CameraManager::class.java) ?: return
        val id = cm.cameraIdList.firstOrNull {
            cm.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK
        } ?: cm.cameraIdList.firstOrNull() ?: run { status.text = "没有可用的摄像头"; return }
        val map = cm.getCameraCharacteristics(id).get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return
        // ~720p: sharp enough for a QR code across a desk, cheap to decode.
        val size = map.getOutputSizes(ImageFormat.YUV_420_888)
            .filter { it.width <= 1920 && it.height <= 1080 }
            .minByOrNull { kotlin.math.abs(it.width * it.height - 1280 * 720) } ?: Size(1280, 720)
        // Portrait screen, landscape sensor: keep the preview's aspect ratio.
        preview.layoutParams = preview.layoutParams.apply {
            height = (resources.displayMetrics.widthPixels - dp(40)) * size.width / size.height
        }
        preview.requestLayout()

        val th = HandlerThread("EdgeFlow-Scan").apply { start() }
        camThread = th
        val handler = Handler(th.looper)
        camHandler = handler
        val ir = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
        reader = ir
        ir.setOnImageAvailableListener({ r ->
            val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
            try {
                if (done.get() || !decoding.compareAndSet(false, true)) return@setOnImageAvailableListener
                val plane = img.planes[0]
                val w = img.width
                val h = img.height
                val buf = plane.buffer
                val y = ByteArray(w * h)
                val stride = plane.rowStride
                for (row in 0 until h) {
                    buf.position(row * stride)
                    buf.get(y, row * w, w)
                }
                val text = try {
                    zxing.decodeWithState(BinaryBitmap(HybridBinarizer(PlanarYUVLuminanceSource(y, w, h, 0, 0, w, h, false)))).text
                } catch (_: Throwable) {
                    null
                } finally {
                    zxing.reset()
                }
                decoding.set(false)
                if (text != null) ui.post { onDecoded(text) }
            } finally {
                img.close()
            }
        }, handler)

        try {
            cm.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onOpened(cam: CameraDevice) {
                    camera = cam
                    val st = preview.surfaceTexture ?: return
                    st.setDefaultBufferSize(size.width, size.height)
                    val surf = Surface(st)
                    @Suppress("DEPRECATION")
                    cam.createCaptureSession(listOf(surf, ir.surface), object : CameraCaptureSession.StateCallback() {
                        override fun onConfigured(s: CameraCaptureSession) {
                            session = s
                            val req = cam.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                                addTarget(surf)
                                addTarget(ir.surface)
                                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
                            }.build()
                            try { s.setRepeatingRequest(req, null, handler) } catch (_: Throwable) {}
                        }

                        override fun onConfigureFailed(s: CameraCaptureSession) {
                            ui.post { status.text = "摄像头启动失败" }
                        }
                    }, handler)
                }

                override fun onDisconnected(cam: CameraDevice) = cam.close()
                override fun onError(cam: CameraDevice, error: Int) {
                    cam.close()
                    ui.post { status.text = "摄像头被占用或出错（$error）" }
                }
            }, handler)
        } catch (e: Throwable) {
            status.text = "无法打开摄像头：${e.message}"
        }
    }

    private fun closeCamera() {
        try { session?.close() } catch (_: Throwable) {}
        try { camera?.close() } catch (_: Throwable) {}
        try { reader?.close() } catch (_: Throwable) {}
        session = null; camera = null; reader = null
        camThread?.quitSafely()
        camThread = null
    }

    // -------------------------------------------------------------------------------------
    // Pairing progress
    // -------------------------------------------------------------------------------------

    private fun onDecoded(text: String) {
        if (done.get()) return
        val ticket = ScanTicket.parse(text)
        if (ticket == null) {
            status.text = if (text.startsWith("WIFI:")) "这是普通热点二维码。请扫描电脑「扫码连接手机」生成的二维码。"
            else "不是 EdgeFlow 连接二维码"
            return
        }
        done.set(true)
        closeCamera()
        preview.visibility = View.GONE
        if (EdgeFlowConnectionService.isConnectedTo(ticket)) {
            title.text = "已连接"
            onProgress("✅ 这台电脑已经和本机建立了加密连接，无需重复配对", true, true)
            return
        }
        title.text = "正在连接电脑"
        EdgeFlowConnectionService.onScanProgress = { msg, finished, ok ->
            ui.post { onProgress(msg, finished, ok) }
        }
        EdgeFlowConnectionService.armScanTicket(ticket)
        status.text = "已识别二维码，正在等待电脑连接…"
        // On the same network the PC finds this phone within a couple of seconds; otherwise join
        // the hotspot from the code.
        ui.postDelayed({
            if (isFinishing || EdgeFlowConnectionService.scanPcSeen()) return@postDelayed
            val ssid = ticket.ssid
            if (ssid != null) {
                status.text = "正在连接电脑热点「$ssid」…\n系统可能会询问是否连接，请选择「连接」"
                if (!EdgeFlowConnectionService.joinPcHotspot(ssid, ticket.passphrase)) {
                    status.text = "无法自动连接热点「$ssid」，请在 WLAN 设置中手动连接"
                }
            }
        }, 5000)
        ui.postDelayed({
            if (isFinishing || EdgeFlowConnectionService.scanPcSeen()) return@postDelayed
            status.text = "仍未找到电脑。请确认电脑上的二维码还在显示，且手机与电脑在同一网络或已连上电脑热点。"
        }, 45_000)
    }

    private fun onProgress(msg: String, finished: Boolean, ok: Boolean) {
        status.text = msg
        if (!finished) return
        status.setTextColor(Color.parseColor(if (ok) "#4ADE80" else "#F87171"))
        if (ok) {
            actionBtn.text = "完成"
            ui.postDelayed({ finish() }, 1500)
        } else {
            actionBtn.text = "关闭"
        }
    }

    override fun onDestroy() {
        closeCamera()
        ui.removeCallbacksAndMessages(null)
        EdgeFlowConnectionService.onScanProgress = null
        EdgeFlowConnectionService.disarmScanTicket()
        super.onDestroy()
    }

    private fun dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()
}
