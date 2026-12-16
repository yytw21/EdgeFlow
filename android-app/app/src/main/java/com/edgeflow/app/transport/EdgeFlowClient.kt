package com.edgeflow.app.transport

import android.os.SystemClock
import java.io.DataOutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicInteger

class EdgeFlowClient(
    private var hostIp: String,
    private val udpPort: Int = 27200
) {
    companion object {
        const val MAGIC: Short = 0xEF20.toShort()
        const val HEADER_LEN = 16
        const val MTU_PAYLOAD = 1334

        const val STREAM_HID_REVERSE: Byte = 0x02
        const val STREAM_VIDEO_NALU: Byte = 0x03
        const val STREAM_AUDIO_PCM: Byte = 0x04

        const val FLAG_KEYFRAME: Int = 0x01
        const val FLAG_EOF: Int = 0x02

        const val TCP_NOTIFICATION = 0x50
        const val TCP_CLIPBOARD_SYNC = 0x51
        const val TCP_HID_REVERSE = 0x52
        const val TCP_VIDEO_NALU = 0x53
        const val TCP_VIDEO_JPEG = 0x54
        const val TCP_CAM_ROTATE = 0x55
    }

    private val socket = DatagramSocket()
    @Volatile
    private var targetAddr: InetAddress? = null
    @Volatile
    private var running = true
    @Volatile
    private var tcpConnected = false

    private val hidSeq = AtomicInteger(0)
    private val videoSeq = AtomicInteger(0)
    private val audioSeq = AtomicInteger(0)

    // Persistent firewall-proof TCP reverse channel (adb reverse tcp:27203 -> PC 127.0.0.1:27203)
    private val tcpQueue = LinkedBlockingQueue<Pair<Int, ByteArray>>(512)
    private val videoQueue = LinkedBlockingQueue<Pair<Int, ByteArray>>(4)
    @Volatile
    var onHostKeyState: ((capsOn: Boolean, chineseOn: Boolean, imeKnown: Boolean) -> Unit)? = null
    @Volatile
    var onHostDiscovered: ((ip: String, pcName: String) -> Unit)? = null

    init {
        EdgeFlowConnectionService.onHostKeyState = { caps, zh, known ->
            onHostKeyState?.invoke(caps, zh, known)
        }
        Thread({ tcpSenderLoop() }, "EdgeFlow-TcpHidTx").apply { isDaemon = true; start() }
        Thread({ videoSenderLoop() }, "EdgeFlow-TcpVideoTx").apply { isDaemon = true; start() }
    }

    private fun lanDiscoveryLoop() {
        try {
            val discSock = DatagramSocket(null).apply {
                reuseAddress = true
                bind(InetSocketAddress(27204))
                soTimeout = 2000
            }
            val buf = ByteArray(256)
            val pkt = DatagramPacket(buf, buf.size)
            while (running) {
                try {
                    discSock.receive(pkt)
                    val msg = String(pkt.data, 0, pkt.length, Charsets.UTF_8)
                    if (msg.startsWith("EDGEFLOW_HOST|")) {
                        val parts = msg.split("|")
                        val pcName = parts.getOrNull(1) ?: "EdgeFlow-PC"
                        val ip = pkt.address?.hostAddress
                        if (!ip.isNullOrEmpty() && ip != hostIp) {
                            setHost(ip)
                            onHostDiscovered?.invoke(ip, pcName)
                        }
                    }
                } catch (_: Throwable) {}
            }
            discSock.close()
        } catch (_: Throwable) {}
    }

    private fun videoSenderLoop() {
        while (running) {
            var sock: Socket? = null
            for (target in listOf("127.0.0.1", hostIp)) {
                try {
                    val s = Socket()
                    s.connect(InetSocketAddress(target, 27203), 600)
                    s.tcpNoDelay = true
                    sock = s
                    break
                } catch (_: Throwable) {}
            }
            if (sock == null) {
                try { Thread.sleep(800) } catch (_: InterruptedException) { break }
                continue
            }
            try {
                sock.use { s ->
                    val out = DataOutputStream(s.getOutputStream())
                    while (running && !s.isClosed) {
                        val (msgType, frame) = videoQueue.take()
                        out.writeInt(1 + frame.size)
                        out.writeByte(msgType)
                        out.write(frame)
                        out.flush()
                    }
                }
            } catch (_: Throwable) {}
        }
    }

    private fun tcpSenderLoop() {
        while (running) {
            var sock: Socket? = null
            for (target in listOf("127.0.0.1", hostIp)) {
                try {
                    val s = Socket()
                    s.connect(InetSocketAddress(target, 27203), 600)
                    s.tcpNoDelay = true
                    sock = s
                    break
                } catch (_: Throwable) {}
            }
            if (sock == null) {
                tcpConnected = false
                try { Thread.sleep(800) } catch (_: InterruptedException) { break }
                continue
            }
            tcpConnected = true
            try {
                sock.use { s ->
                    // Background reader for PC -> Phone CapsLock & IME state sync ([0x56, flags])
                    Thread({
                        try {
                            val inp = s.getInputStream()
                            val buf = ByteArray(2)
                            while (running && !s.isClosed) {
                                val b0 = inp.read()
                                if (b0 < 0) break
                                if (b0 == 0x56) {
                                    val flags = inp.read()
                                    if (flags < 0) break
                                    val caps = (flags and 1) != 0
                                    val zh = (flags and 2) != 0
                                    val known = (flags and 4) != 0
                                    onHostKeyState?.invoke(caps, zh, known)
                                }
                            }
                        } catch (_: Throwable) {}
                    }, "EdgeFlow-TcpStateRx").apply { isDaemon = true; start() }

                    val out = DataOutputStream(s.getOutputStream())
                    var pendingNext: Pair<Int, ByteArray>? = null
                    while (running && !s.isClosed) {
                        var item = pendingNext ?: tcpQueue.take()
                        pendingNext = null
                        // Coalesce consecutive Move events (type 0x52, sub 0x01) for zero-backlog <2ms latency
                        if (item.first == TCP_HID_REVERSE && item.second.size == 9 && item.second[0] == 0x01.toByte()) {
                            val bb = ByteBuffer.wrap(item.second).order(ByteOrder.BIG_ENDIAN)
                            bb.get()
                            var sumDx = bb.float
                            var sumDy = bb.float
                            while (true) {
                                val next = tcpQueue.poll() ?: break
                                if (next.first == TCP_HID_REVERSE && next.second.size == 9 && next.second[0] == 0x01.toByte()) {
                                    val nb = ByteBuffer.wrap(next.second).order(ByteOrder.BIG_ENDIAN)
                                    nb.get()
                                    sumDx += nb.float
                                    sumDy += nb.float
                                } else {
                                    pendingNext = next
                                    break
                                }
                            }
                            val merged = ByteBuffer.allocate(9).order(ByteOrder.BIG_ENDIAN)
                                .put(0x01.toByte()).putFloat(sumDx).putFloat(sumDy).array()
                            item = TCP_HID_REVERSE to merged
                        }
                        out.writeInt(1 + item.second.size)
                        out.writeByte(item.first)
                        if (item.second.isNotEmpty()) out.write(item.second)
                        out.flush()
                    }
                }
            } catch (_: Throwable) {
                tcpConnected = false
            }
        }
    }

    fun setHost(ip: String) {
        hostIp = ip.trim()
        Thread {
            try { targetAddr = InetAddress.getByName(hostIp) } catch (_: Throwable) {}
        }.start()
    }

    private fun nowPtsUs(): Long = SystemClock.elapsedRealtimeNanos() / 1000L

    private fun sendUdp(streamId: Byte, flags: Int, seq: Int, ptsUs: Long, payload: ByteArray, offset: Int, len: Int) {
        val buf = ByteBuffer.allocate(HEADER_LEN + len).order(ByteOrder.BIG_ENDIAN)
        buf.putShort(MAGIC)
        buf.put(streamId)
        buf.put(flags.toByte())
        buf.putInt(seq)
        buf.putLong(ptsUs)
        buf.put(payload, offset, len)
        val bytes = buf.array()
        if (EdgeFlowConnectionService.sendUdpPacket(bytes)) return
        val addr = targetAddr ?: return
        try {
            socket.send(DatagramPacket(bytes, bytes.size, addr, udpPort))
        } catch (_: Throwable) {}
    }

    private fun sendReverseHid(payload: ByteArray) {
        if (EdgeFlowConnectionService.isTcpConnected()) {
            EdgeFlowConnectionService.sendTcpFrame(TCP_HID_REVERSE, payload)
        } else if (tcpConnected) {
            if (!tcpQueue.offer(TCP_HID_REVERSE to payload)) {
                tcpQueue.poll()
                tcpQueue.offer(TCP_HID_REVERSE to payload)
            }
        } else {
            Thread {
                sendUdp(STREAM_HID_REVERSE, FLAG_EOF, hidSeq.incrementAndGet(), nowPtsUs(), payload, 0, payload.size)
            }.start()
        }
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
        val data = "$title|$body".toByteArray(Charsets.UTF_8)
        if (!EdgeFlowConnectionService.sendTcpFrame(TCP_NOTIFICATION, data)) {
            tcpQueue.offer(TCP_NOTIFICATION to data)
        }
    }

    fun sendClipboardToPc(text: String) {
        val data = text.toByteArray(Charsets.UTF_8)
        if (!EdgeFlowConnectionService.sendTcpFrame(TCP_CLIPBOARD_SYNC, data)) {
            tcpQueue.offer(TCP_CLIPBOARD_SYNC to data)
        }
    }

    fun sendVideoNalu(nalu: ByteArray, isKeyFrame: Boolean, ptsUs: Long = nowPtsUs()) {
        if (!EdgeFlowConnectionService.sendTcpFrame(TCP_VIDEO_NALU, nalu)) {
            if (!videoQueue.offer(TCP_VIDEO_NALU to nalu)) {
                videoQueue.poll()
                videoQueue.offer(TCP_VIDEO_NALU to nalu)
            }
        }
    }

    fun sendVideoJpeg(jpeg: ByteArray) {
        if (!EdgeFlowConnectionService.sendTcpFrame(TCP_VIDEO_JPEG, jpeg)) {
            if (!videoQueue.offer(TCP_VIDEO_JPEG to jpeg)) {
                videoQueue.poll()
                videoQueue.offer(TCP_VIDEO_JPEG to jpeg)
            }
        }
    }

    fun sendCamRotation(quarters: Int) {
        val data = byteArrayOf((quarters and 3).toByte())
        if (!EdgeFlowConnectionService.sendTcpFrame(TCP_CAM_ROTATE, data)) {
            tcpQueue.offer(TCP_CAM_ROTATE to data)
        }
    }

    fun sendCamStop() {
        videoQueue.clear()
        EdgeFlowConnectionService.sendTcpFrame(TCP_VIDEO_JPEG, ByteArray(0))
        videoQueue.offer(TCP_VIDEO_JPEG to ByteArray(0))
        tcpQueue.offer(TCP_VIDEO_JPEG to ByteArray(0))
    }

    fun sendAudioPcm(pcm: ByteArray, len: Int, ptsUs: Long = nowPtsUs()) {
        var offset = 0
        while (offset < len) {
            val chunk = minOf(MTU_PAYLOAD, len - offset)
            val flags = if (offset + chunk >= len) FLAG_EOF else 0
            sendUdp(STREAM_AUDIO_PCM, flags, audioSeq.incrementAndGet(), ptsUs, pcm, offset, chunk)
            offset += chunk
        }
    }

    fun close() {
        running = false
        socket.close()
    }
}
