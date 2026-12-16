package com.edgeflow.app.transport

import android.os.SystemClock
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Phone -> PC sending API used by the UI, camera and audio code. Everything goes through the
 * authenticated EdgeLink/3 session owned by [EdgeFlowConnectionService]; when no session is live
 * the data is dropped. (The old plaintext TCP :27203 / UDP :27200 fallbacks were removed: they let
 * anyone on the network inject input into the PC.)
 */
class EdgeFlowClient {
    companion object {
        const val MTU_PAYLOAD = 1334

        const val FLAG_KEYFRAME: Int = 0x01
        const val FLAG_EOF: Int = 0x02

        const val TCP_NOTIFICATION = 0x50
        const val TCP_CLIPBOARD_SYNC = 0x51
        const val TCP_HID_REVERSE = 0x52
        const val TCP_VIDEO_NALU = 0x53
        const val TCP_VIDEO_JPEG = 0x54
        const val TCP_CAM_ROTATE = 0x55
    }

    @Volatile
    var onHostKeyState: ((capsOn: Boolean, chineseOn: Boolean, imeKnown: Boolean) -> Unit)? = null

    init {
        EdgeFlowConnectionService.onHostKeyState = { caps, zh, known ->
            onHostKeyState?.invoke(caps, zh, known)
        }
    }

    private fun nowPtsUs(): Long = SystemClock.elapsedRealtimeNanos() / 1000L

    /** Every reverse-HID event carries the phone's send time so the PC can measure latency. */
    private fun sendReverseHid(payload: ByteArray) {
        val framed = ByteBuffer.allocate(8 + payload.size).order(ByteOrder.BIG_ENDIAN)
            .putLong(EdgeFlowConnectionService.nowUs()).put(payload).array()
        EdgeFlowConnectionService.sendTcpFrame(EdgeFlowConnectionService.TCP_HID_REVERSE_TS, framed)
    }

    fun sendHidMove(dx: Float, dy: Float) {
        val p = ByteBuffer.allocate(9).order(ByteOrder.BIG_ENDIAN)
            .put(0x01.toByte()).putFloat(dx).putFloat(dy).array()
        sendReverseHid(p)
    }

    fun sendHidScroll(dx: Float, dy: Float) {
        val p = ByteBuffer.allocate(9).order(ByteOrder.BIG_ENDIAN)
            .put(0x02.toByte()).putFloat(dx).putFloat(dy).array()
        sendReverseHid(p)
    }

    fun sendHidButton(button: Int, down: Boolean) {
        sendReverseHid(byteArrayOf(0x03, button.toByte(), if (down) 1 else 0))
    }

    fun sendHidGesture(kind: Int) {
        sendReverseHid(byteArrayOf(0x04, kind.toByte()))
    }

    fun sendTextChar(ch: Char) {
        val p = ByteBuffer.allocate(3).order(ByteOrder.BIG_ENDIAN)
            .put(0x05.toByte()).putShort(ch.code.toShort()).array()
        sendReverseHid(p)
    }

    fun sendKey(vk: Int, down: Boolean) {
        val p = ByteBuffer.allocate(4).order(ByteOrder.BIG_ENDIAN)
            .put(0x06.toByte()).putShort(vk.toShort()).put(if (down) 1 else 0).array()
        sendReverseHid(p)
    }

    fun sendKeyTap(vk: Int) {
        sendKey(vk, true)
        sendKey(vk, false)
    }

    fun sendNotificationToPc(title: String, body: String) {
        EdgeFlowConnectionService.sendTcpFrame(TCP_NOTIFICATION, "$title|$body".toByteArray(Charsets.UTF_8))
    }

    fun sendClipboardToPc(text: String) {
        EdgeFlowConnectionService.sendTcpFrame(TCP_CLIPBOARD_SYNC, text.toByteArray(Charsets.UTF_8))
    }

    @Suppress("UNUSED_PARAMETER")
    fun sendVideoNalu(nalu: ByteArray, isKeyFrame: Boolean, ptsUs: Long = nowPtsUs()) {
        EdgeFlowConnectionService.sendTcpFrame(TCP_VIDEO_NALU, nalu)
    }

    fun sendVideoJpeg(jpeg: ByteArray) {
        EdgeFlowConnectionService.sendTcpFrame(TCP_VIDEO_JPEG, jpeg)
    }

    fun sendCamRotation(quarters: Int) {
        EdgeFlowConnectionService.sendTcpFrame(TCP_CAM_ROTATE, byteArrayOf((quarters and 3).toByte()))
    }

    fun sendCamStop() {
        EdgeFlowConnectionService.sendTcpFrame(TCP_VIDEO_JPEG, ByteArray(0))
    }

    fun sendAudioPcm(pcm: ByteArray, len: Int, ptsUs: Long = nowPtsUs()) {
        var offset = 0
        while (offset < len) {
            val chunk = minOf(MTU_PAYLOAD, len - offset)
            val flags = if (offset + chunk >= len) FLAG_EOF else 0
            EdgeFlowConnectionService.sendUdpStream(EdgeFlowConnectionService.STREAM_AUDIO_PCM, flags, ptsUs, pcm, offset, chunk)
            offset += chunk
        }
    }

    fun close() {
        EdgeFlowConnectionService.onHostKeyState = null
    }
}
