package com.edgeflow.app.camera_streamer

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.ImageFormat
import android.graphics.Rect
import android.graphics.YuvImage
import android.hardware.camera2.*
import android.media.Image
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Range
import android.view.Surface
import com.edgeflow.app.transport.EdgeFlowClient
import java.io.ByteArrayOutputStream

class Camera2Streamer(
    private val context: Context,
    private val client: EdgeFlowClient
) {
    private val camManager = context.getSystemService(Context.CAMERA_SERVICE) as CameraManager
    private var bgThread: HandlerThread? = null
    private var bgHandler: Handler? = null
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var imageReader: ImageReader? = null
    private var mediaCodec: MediaCodec? = null
    private var codecInputSurface: Surface? = null
    private var codecDrainThread: Thread? = null
    private var usingH264 = false
    private var previewSurface: Surface? = null

    private var backCameraIds: List<String> = emptyList()
    private var frontCameraIds: List<String> = emptyList()
    private var useFront = false
    private var currentBackIndex = 0
    private var torchEnabled = false
    private var zoomRatio = 1.0f
    private var rotationQuarters = 1 // Default 90° for upright phone
    @Volatile
    var centerStageEnabled = false
    private var centerStage: KalmanCenterStage? = null
    private var activeSensorRect: Rect? = null
    private var zoomRange: Range<Float> = Range(1.0f, 4.0f)
    @Volatile
    private var streaming = false

    init {
        backCameraIds = camManager.cameraIdList.filter { id ->
            camManager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK
        }
        frontCameraIds = camManager.cameraIdList.filter { id ->
            camManager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_FRONT
        }
    }

    fun isStreaming(): Boolean = streaming
    fun isFrontCamera(): Boolean = useFront
    fun getZoomRatio(): Float = zoomRatio
    fun getRotationDegrees(): Int = (rotationQuarters and 3) * 90
    fun setPreviewSurface(surface: Surface?) { previewSurface = surface }

    private fun activeCameraId(): String? {
        return if (useFront && frontCameraIds.isNotEmpty()) {
            frontCameraIds[0]
        } else if (backCameraIds.isNotEmpty()) {
            backCameraIds[currentBackIndex % backCameraIds.size]
        } else {
            frontCameraIds.firstOrNull()
        }
    }

    @SuppressLint("MissingPermission")
    fun start(width: Int = 1280, height: Int = 720, fps: Int = 30): Boolean {
        val camId = activeCameraId() ?: return false
        if (streaming) return true
        if (context.checkSelfPermission(android.Manifest.permission.CAMERA) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
            return false
        }
        streaming = true
        bgThread = HandlerThread("EdgeFlow-Cam2").apply { start() }
        bgHandler = Handler(bgThread!!.looper)

        val chars = camManager.getCameraCharacteristics(camId)
        activeSensorRect = chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE)
        centerStage = activeSensorRect?.let { KalmanCenterStage(it) }
        if (Build.VERSION.SDK_INT >= 30) {
            chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE)?.let { zoomRange = it }
        }
        client.sendCamRotation(rotationQuarters)

        // Primary path: GPU Zero-Copy Camera2 -> MediaCodec H.264 InputSurface (low-latency, 0 B-frames)
        var encodeTargetSurface: Surface? = null
        usingH264 = false
        try {
            val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
                setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                setInteger(MediaFormat.KEY_BIT_RATE, 4_000_000)
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
                setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                if (Build.VERSION.SDK_INT >= 30) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
            }
            val codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
            codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val surf = codec.createInputSurface()
            codec.start()
            mediaCodec = codec
            codecInputSurface = surf
            encodeTargetSurface = surf
            usingH264 = true
            startH264DrainThread(codec)
            Log.i("EdgeFlowCam", "Started GPU zero-copy MediaCodec H.264 encoder ${width}x${height}@${fps}")
        } catch (e: Throwable) {
            Log.w("EdgeFlowCam", "MediaCodec H.264 unavailable (${e.message}), falling back to zero-GC JPEG")
            try { mediaCodec?.release() } catch (_: Throwable) {}
            mediaCodec = null
            codecInputSurface = null
        }

        if (!usingH264) {
            val reader = ImageReader.newInstance(width, height, ImageFormat.YUV_420_888, 2)
            val jpegOut = ByteArrayOutputStream(128 * 1024)
            var nv21Buf = ByteArray(width * height * 3 / 2)
            var lastSendMs = 0L

            reader.setOnImageAvailableListener({ r ->
                val img = r.acquireLatestImage() ?: return@setOnImageAvailableListener
                try {
                    val now = System.currentTimeMillis()
                    if (streaming && now - lastSendMs >= 28L) {
                        lastSendMs = now
                        val needed = img.width * img.height * 3 / 2
                        if (nv21Buf.size != needed) nv21Buf = ByteArray(needed)
                        yuv420ToNv21(img, nv21Buf)
                        jpegOut.reset()
                        YuvImage(nv21Buf, ImageFormat.NV21, img.width, img.height, null)
                            .compressToJpeg(Rect(0, 0, img.width, img.height), 82, jpegOut)
                        client.sendVideoJpeg(jpegOut.toByteArray())
                    }
                } catch (_: Throwable) {
                } finally {
                    img.close()
                }
            }, bgHandler)
            imageReader = reader
            encodeTargetSurface = reader.surface
        }

        val streamSurface = encodeTargetSurface ?: return false

        camManager.openCamera(camId, object : CameraDevice.StateCallback() {
            override fun onOpened(cam: CameraDevice) {
                cameraDevice = cam
                val targets = mutableListOf(streamSurface)
                previewSurface?.let { if (it.isValid) targets.add(it) }
                @Suppress("DEPRECATION")
                cam.createCaptureSession(targets, object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        captureSession = session
                        applyCaptureRequest(cam, session, null)
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) {}
                }, bgHandler)
            }

            override fun onDisconnected(cam: CameraDevice) { cam.close() }
            override fun onError(cam: CameraDevice, error: Int) { cam.close() }
        }, bgHandler)
        return true
    }

    private fun startH264DrainThread(codec: MediaCodec) {
        codecDrainThread = Thread({
            val info = MediaCodec.BufferInfo()
            var csdConfig: ByteArray? = null
            while (streaming) {
                try {
                    val outIdx = codec.dequeueOutputBuffer(info, 20_000L)
                    if (outIdx >= 0) {
                        val buf = codec.getOutputBuffer(outIdx)
                        if (buf != null && info.size > 0) {
                            buf.position(info.offset)
                            buf.limit(info.offset + info.size)
                            val nalu = ByteArray(info.size)
                            buf.get(nalu)
                            val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                            val isKey = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0
                            if (isConfig) {
                                csdConfig = nalu
                                client.sendVideoNalu(nalu, true)
                            } else if (isKey && csdConfig != null) {
                                val combined = ByteArray(csdConfig!!.size + nalu.size)
                                System.arraycopy(csdConfig!!, 0, combined, 0, csdConfig!!.size)
                                System.arraycopy(nalu, 0, combined, csdConfig!!.size, nalu.size)
                                client.sendVideoNalu(combined, true)
                            } else {
                                client.sendVideoNalu(nalu, isKey)
                            }
                        }
                        codec.releaseOutputBuffer(outIdx, false)
                    }
                } catch (_: Throwable) {
                    if (!streaming) break
                }
            }
        }, "EdgeFlow-H264Drain").apply { isDaemon = true; start() }
    }

    private fun applyCaptureRequest(cam: CameraDevice, session: CameraCaptureSession, cropOverride: Rect?) {
        val surf = codecInputSurface ?: imageReader?.surface ?: return
        try {
            val req = cam.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                addTarget(surf)
                previewSurface?.let { if (it.isValid) addTarget(it) }
                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
                set(CaptureRequest.STATISTICS_FACE_DETECT_MODE, CaptureRequest.STATISTICS_FACE_DETECT_MODE_SIMPLE)
                if (!useFront && torchEnabled) {
                    set(CaptureRequest.FLASH_MODE, CaptureRequest.FLASH_MODE_TORCH)
                } else {
                    set(CaptureRequest.FLASH_MODE, CaptureRequest.FLASH_MODE_OFF)
                }
                if (cropOverride != null) {
                    set(CaptureRequest.SCALER_CROP_REGION, cropOverride)
                } else if (Build.VERSION.SDK_INT >= 30) {
                    set(CaptureRequest.CONTROL_ZOOM_RATIO, zoomRatio.coerceIn(zoomRange.lower, zoomRange.upper))
                } else {
                    activeSensorRect?.let { sr ->
                        val z = zoomRatio.coerceAtLeast(1.0f)
                        val cw = (sr.width() / z).toInt()
                        val ch = (sr.height() / z).toInt()
                        val l = (sr.width() - cw) / 2
                        val t = (sr.height() - ch) / 2
                        set(CaptureRequest.SCALER_CROP_REGION, Rect(l, t, l + cw, t + ch))
                    }
                }
            }
            session.setRepeatingRequest(req.build(), object : CameraCaptureSession.CaptureCallback() {
                private var fc = 0
                override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, res: TotalCaptureResult) {
                    if (!centerStageEnabled || !streaming) return
                    fc++
                    if (fc % 6 != 0) return
                    val tracker = centerStage ?: return
                    val crop = tracker.update(res.get(CaptureResult.STATISTICS_FACES))
                    applyCaptureRequest(cam, s, crop)
                }
            }, bgHandler)
        } catch (_: Throwable) {}
    }

    fun switchFrontBack(): Boolean {
        useFront = !useFront
        rotationQuarters = if (useFront) 3 else 1
        zoomRatio = 1.0f
        if (streaming) {
            stop()
            start()
        } else {
            client.sendCamRotation(rotationQuarters)
        }
        return useFront
    }

    fun switchLens() {
        if (useFront) {
            switchFrontBack()
            return
        }
        if (backCameraIds.size <= 1) return
        currentBackIndex = (currentBackIndex + 1) % backCameraIds.size
        if (streaming) {
            stop()
            start()
        }
    }

    fun setZoom(ratio: Float): Float {
        zoomRatio = ratio.coerceIn(zoomRange.lower, zoomRange.upper.coerceAtMost(8.0f))
        val cam = cameraDevice
        val sess = captureSession
        if (streaming && cam != null && sess != null) {
            applyCaptureRequest(cam, sess, null)
        }
        return zoomRatio
    }

    fun rotate90(): Int {
        rotationQuarters = (rotationQuarters + 1) and 3
        client.sendCamRotation(rotationQuarters)
        return rotationQuarters * 90
    }

    fun toggleTorch(): Boolean {
        torchEnabled = !torchEnabled
        val cam = cameraDevice
        val sess = captureSession
        if (streaming && cam != null && sess != null) {
            applyCaptureRequest(cam, sess, null)
        }
        return torchEnabled
    }

    private fun yuv420ToNv21(image: Image, nv21: ByteArray) {
        val w = image.width
        val h = image.height
        val yPlane = image.planes[0]
        val yBuf = yPlane.buffer
        val yRowStride = yPlane.rowStride
        var dstPos = 0
        for (row in 0 until h) {
            yBuf.position(row * yRowStride)
            yBuf.get(nv21, dstPos, w)
            dstPos += w
        }
        val uPlane = image.planes[1]
        val vPlane = image.planes[2]
        val uBuf = uPlane.buffer
        val vBuf = vPlane.buffer
        val uvRowStride = uPlane.rowStride
        val uvPixStride = uPlane.pixelStride
        for (row in 0 until h / 2) {
            val rowOff = row * uvRowStride
            for (col in 0 until w / 2) {
                val idx = rowOff + col * uvPixStride
                nv21[dstPos++] = vBuf.get(idx)
                nv21[dstPos++] = uBuf.get(idx)
            }
        }
    }

    fun stop() {
        val wasStreaming = streaming
        streaming = false
        if (wasStreaming) {
            client.sendCamStop()
            if (usingH264) client.sendVideoNalu(ByteArray(0), false)
        }
        try { captureSession?.close() } catch (_: Throwable) {}
        try { cameraDevice?.close() } catch (_: Throwable) {}
        try { mediaCodec?.stop(); mediaCodec?.release() } catch (_: Throwable) {}
        try { codecInputSurface?.release() } catch (_: Throwable) {}
        try { imageReader?.close() } catch (_: Throwable) {}
        codecDrainThread?.join(250)
        bgThread?.quitSafely()
        captureSession = null; cameraDevice = null; mediaCodec = null; codecInputSurface = null
        codecDrainThread = null; imageReader = null; bgThread = null; usingH264 = false
    }
}
