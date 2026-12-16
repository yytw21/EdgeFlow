package com.edgeflow.app.transport

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkRequest
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.provider.Settings
import android.util.DisplayMetrics
import android.util.Log
import android.view.WindowManager
import com.edgeflow.app.audio_streamer.AudioPlaybackService
import com.edgeflow.app.ui.MainActivity
import org.json.JSONObject
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.security.SecureRandom
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicLong

/**
 * EdgeLink v2 Reversed Connection Foreground Service:
 * - UDP :27204 Discovery Responder (replies with edgelink/2 JSON)
 * - NSD _edgelink._tcp. advertisement
 * - TCP :27210 Encrypted Control & Reliable Reverse Channel (ChaCha20 + X25519)
 * - UDP :27212 Single-Port Multiplexed Real-Time Media/HID Plane (stateful firewall hole-punched by PC)
 */
class EdgeFlowConnectionService : Service() {

    companion object {
        private const val TAG = "EdgeFlowConnSvc"
        private const val CHANNEL_ID = "edgeflow_conn_v2"
        private const val NOTIF_ID = 27210

        const val DISCOVERY_PORT = 27204
        const val CTRL_PORT = 27210
        const val UDP_PORT = 27212

        const val TCP_AUTH_HELLO = 0x01
        const val TCP_AUTH_SAS_CONFIRM = 0x02
        const val TCP_AUTH_CHALLENGE = 0x03
        const val TCP_AUTH_OK = 0x04
        const val TCP_CAM_CTRL = 0x20
        const val TCP_PLI_REQ = 0x21
        const val TCP_PING = 0x40
        const val TCP_PONG = 0x41
        const val TCP_NOTIFICATION = 0x50
        const val TCP_CLIPBOARD_SYNC = 0x51
        const val TCP_HID_REVERSE = 0x52
        const val TCP_VIDEO_NALU = 0x53
        const val TCP_VIDEO_JPEG = 0x54
        const val TCP_CAM_ROTATE = 0x55
        const val TCP_KEY_IME_STATE = 0x56
        const val TCP_L1_HID_INPUT = 0x60
        const val TCP_TIER_UPDATE = 0x61
        const val TCP_ADB_PORT_REPORT = 0x62

        @Volatile
        private var instance: EdgeFlowConnectionService? = null

        @Volatile
        var isAccessibilityActive: Boolean = false

        @Volatile
        var isDaemonAliveLocal: Boolean = false

        @Volatile
        var onL1HidPacket: ((ByteArray) -> Unit)? = null

        @Volatile
        var onStatusChanged: ((connected: Boolean, pcName: String, sasCode: String?, tier: String) -> Unit)? = null

        @Volatile
        var onCamCtrlReceived: ((String) -> Unit)? = null

        @Volatile
        var onHostKeyState: ((capsOn: Boolean, chineseOn: Boolean, imeKnown: Boolean) -> Unit)? = null

        fun start(context: Context) {
            val intent = Intent(context, EdgeFlowConnectionService::class.java)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun sendTcpFrame(msgType: Int, payload: ByteArray): Boolean {
            val svc = instance ?: return false
            if (!svc.sessionAuthenticated) return false
            if (msgType == TCP_VIDEO_NALU || msgType == TCP_VIDEO_JPEG) {
                while (svc.videoTxQueue.size >= 3) svc.videoTxQueue.poll()
                return svc.videoTxQueue.offer(msgType to payload)
            }
            if (!svc.ctrlTxQueue.offer(msgType to payload)) {
                svc.ctrlTxQueue.poll()
                return svc.ctrlTxQueue.offer(msgType to payload)
            }
            return true
        }

        fun sendUdpPacket(pkt: ByteArray): Boolean {
            val svc = instance ?: return false
            val target = svc.pcUdpAddr ?: return false
            val sock = svc.udpSocket ?: return false
            return try {
                sock.send(DatagramPacket(pkt, pkt.size, target))
                true
            } catch (_: Throwable) {
                false
            }
        }

        fun isTcpConnected(): Boolean = instance?.sessionAuthenticated == true

        fun currentHidTier(): String = when {
            isDaemonAliveLocal -> "L2"
            isAccessibilityActive -> "L1"
            else -> "L0"
        }
    }

    @Volatile
    private var running = false
    @Volatile
    private var sessionAuthenticated = false
    @Volatile
    private var pcUdpAddr: SocketAddress? = null

    private var udpSocket: DatagramSocket? = null
    private var tcpServer: ServerSocket? = null
    private var discoverySocket: DatagramSocket? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var nsdManager: NsdManager? = null
    private var nsdRegListener: NsdManager.RegistrationListener? = null
    private var adbConnectDiscoveryListener: NsdManager.DiscoveryListener? = null
    private var netCallback: ConnectivityManager.NetworkCallback? = null

    private val ctrlTxQueue = LinkedBlockingQueue<Pair<Int, ByteArray>>(512)
    private val videoTxQueue = LinkedBlockingQueue<Pair<Int, ByteArray>>(4)
    private val txCounter = AtomicLong(1)

    private lateinit var identity: EdgeLinkCrypto.Identity

    override fun onCreate() {
        super.onCreate()
        instance = this
        running = true
        identity = EdgeLinkCrypto.loadOrCreateIdentity(this)

        ensureNotificationChannel()
        val notif = buildNotification("等待电脑自动发现与免 ADB 连接...")
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
            } else {
                startForeground(NOTIF_ID, notif)
            }
        } catch (e: Throwable) {
            Log.e(TAG, "startForeground failed: ${e.message}")
        }

        acquireLocks()
        startDiscoveryResponder()
        startUdpMultiplexServer()
        startTcpControlServer()
        registerNsdService()
        registerNetworkCallback()
        startTierProbeLoop()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_STICKY

    override fun onDestroy() {
        running = false
        sessionAuthenticated = false
        if (instance === this) instance = null
        try { discoverySocket?.close() } catch (_: Throwable) {}
        try { udpSocket?.close() } catch (_: Throwable) {}
        try { tcpServer?.close() } catch (_: Throwable) {}
        unregisterNsd()
        unregisterNetworkCallback()
        try { if (wifiLock?.isHeld == true) wifiLock?.release() } catch (_: Throwable) {}
        try { if (wakeLock?.isHeld == true) wakeLock?.release() } catch (_: Throwable) {}
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun acquireLocks() {
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "EdgeFlow::ConnSvc").apply {
                setReferenceCounted(false)
                acquire()
            }
        } catch (_: Throwable) {}
        try {
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                WifiManager.WIFI_MODE_FULL_LOW_LATENCY
            } else {
                @Suppress("DEPRECATION")
                WifiManager.WIFI_MODE_FULL_HIGH_PERF
            }
            wifiLock = wm.createWifiLock(mode, "EdgeFlow::ConnWifi").apply {
                setReferenceCounted(false)
                acquire()
            }
        } catch (_: Throwable) {}
    }

    private fun buildDiscoveryJson(): ByteArray {
        val obj = JSONObject()
        obj.put("proto", "edgelink/2")
        obj.put("device_id", identity.deviceId)
        obj.put("name", Build.MODEL ?: "Android")
        obj.put("pubkey", identity.pubkeyHex)
        obj.put("pocketfs_port", 19600)
        obj.put("edgeflow_ctrl_port", CTRL_PORT)
        obj.put("edgeflow_udp_port", UDP_PORT)
        obj.put("hid_tier", currentHidTier())
        return obj.toString().toByteArray(Charsets.UTF_8)
    }

    private fun startDiscoveryResponder() {
        Thread({
            try {
                val sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    bind(InetSocketAddress(DISCOVERY_PORT))
                }
                discoverySocket = sock
                val buf = ByteArray(512)
                val pkt = DatagramPacket(buf, buf.size)
                while (running) {
                    try {
                        sock.receive(pkt)
                        val msg = String(pkt.data, 0, pkt.length, Charsets.UTF_8).trim()
                        if (msg == "EDGELINK_DISCOVER_V2" || msg.startsWith("EDGELINK_DISCOVER")) {
                            val reply = buildDiscoveryJson()
                            sock.send(DatagramPacket(reply, reply.size, pkt.socketAddress))
                        }
                    } catch (e: Throwable) {
                        if (!running) break
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "Discovery responder error: ${e.message}")
            }
        }, "EdgeFlow-DiscV2").apply { isDaemon = true; start() }
    }

    private fun startUdpMultiplexServer() {
        Thread({
            try {
                val sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    bind(InetSocketAddress(UDP_PORT))
                }
                udpSocket = sock
                val buf = ByteArray(2048)
                val pkt = DatagramPacket(buf, buf.size)
                while (running) {
                    try {
                        sock.receive(pkt)
                        if (pkt.length < 2) continue
                        pcUdpAddr = pkt.socketAddress
                        val magic = ((pkt.data[0].toInt() and 0xFF) shl 8) or (pkt.data[1].toInt() and 0xFF)
                        if (magic == 0xEF40) {
                            // Direct IMA-ADPCM PC -> Phone audio packet on :27212
                            AudioPlaybackService.pushAudioPacket(pkt.data, pkt.length)
                        } else if (magic == 0xEF20 && pkt.length >= 16) {
                            val streamId = pkt.data[2].toInt() and 0xFF
                            when (streamId) {
                                0x00 -> {} // STREAM_UDP_HELLO hole-punch heartbeat
                                0x01 -> {
                                    // STREAM_HID_FORWARD -> L1 Accessibility
                                    val payload = pkt.data.copyOfRange(16, pkt.length)
                                    onL1HidPacket?.invoke(payload)
                                }
                                0x04 -> {
                                    val payload = pkt.data.copyOfRange(16, pkt.length)
                                    AudioPlaybackService.pushAudioPacket(payload, payload.size)
                                }
                            }
                        }
                    } catch (e: Throwable) {
                        if (!running) break
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "UDP multiplex error: ${e.message}")
            }
        }, "EdgeFlow-Udp27212").apply { isDaemon = true; start() }
    }

    private fun startTcpControlServer() {
        Thread({
            try {
                val srv = ServerSocket().apply {
                    reuseAddress = true
                    bind(InetSocketAddress(CTRL_PORT))
                }
                tcpServer = srv
                while (running) {
                    val client = try { srv.accept() } catch (_: Throwable) { break }
                    Thread({ handlePcSession(client) }, "EdgeFlow-CtrlSession").apply {
                        isDaemon = true
                        start()
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "TCP control server error: ${e.message}")
            }
        }, "EdgeFlow-Tcp27210").apply { isDaemon = true; start() }
    }

    private fun queryDisplaySize(): Pair<Int, Int> {
        return try {
            val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
            val dm = DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealMetrics(dm)
            dm.widthPixels to dm.heightPixels
        } catch (_: Throwable) {
            1080 to 2400
        }
    }

    private fun handlePcSession(sock: Socket) {
        var pcName = "EdgeFlow-PC"
        try {
            sock.tcpNoDelay = true
            sock.soTimeout = 5000
            val inp = DataInputStream(sock.getInputStream())
            val out = DataOutputStream(sock.getOutputStream())

            // 1. Read PC TCP_AUTH_HELLO
            val firstLen = inp.readInt()
            if (firstLen < 1 || firstLen > 65536) return
            val firstType = inp.readUnsignedByte()
            if (firstType != TCP_AUTH_HELLO) return
            val firstPayload = ByteArray(firstLen - 1)
            inp.readFully(firstPayload)
            val pcHello = JSONObject(String(firstPayload, Charsets.UTF_8))
            val pcId = pcHello.optString("pc_id", "EdgeFlow-PC")
            pcName = pcId
            val pcPubHex = pcHello.optString("pubkey", "")
            val pcPub = EdgeLinkCrypto.hexToBytes(pcPubHex) ?: return

            // 2. Send Phone TCP_AUTH_HELLO
            val nonceBytes = ByteArray(8)
            SecureRandom().nextBytes(nonceBytes)
            val phoneNonce = EdgeLinkCrypto.bytesToHex(nonceBytes)
            val (w, h) = queryDisplaySize()
            val reply = JSONObject().apply {
                put("device_id", identity.deviceId)
                put("name", Build.MODEL ?: "Android")
                put("pubkey", identity.pubkeyHex)
                put("hid_tier", currentHidTier())
                put("w", w)
                put("h", h)
                put("nonce", phoneNonce)
            }.toString().toByteArray(Charsets.UTF_8)
            out.writeInt(1 + reply.size)
            out.writeByte(TCP_AUTH_HELLO)
            out.write(reply)
            out.flush()

            // 3. Derive X25519 + SAS
            val shared = EdgeLinkCrypto.x25519(identity.secret, pcPub)
            val (derivedKey, sas) = EdgeLinkCrypto.deriveSessionAndSas(shared, pcPub, identity.pubkey)
            val storedKey = EdgeLinkCrypto.getTrustedKey(this, pcId)

            // Wait for SAS confirm or trusted challenge
            sock.soTimeout = 60_000
            val authLen = inp.readInt()
            if (authLen < 10 || authLen > 65536) return
            val marker = inp.readUnsignedByte()
            if (marker != 0xFF) return
            val ctr = inp.readLong()
            val cipher = ByteArray(authLen - 9)
            inp.readFully(cipher)

            var activeKey: ByteArray? = null
            if (storedKey != null) {
                val tryStored = cipher.copyOf()
                EdgeLinkCrypto.chacha20Xor(storedKey, EdgeLinkCrypto.makeNonce(1, ctr), 1, tryStored)
                if ((tryStored[0].toInt() and 0xFF) == TCP_AUTH_CHALLENGE) {
                    val body = String(tryStored, 1, tryStored.size - 1, Charsets.UTF_8)
                    if (body.contains(phoneNonce)) {
                        activeKey = storedKey
                    }
                }
            }
            if (activeKey == null) {
                val tryDerived = cipher.copyOf()
                EdgeLinkCrypto.chacha20Xor(derivedKey, EdgeLinkCrypto.makeNonce(1, ctr), 1, tryDerived)
                val msgType = tryDerived[0].toInt() and 0xFF
                if (msgType == TCP_AUTH_SAS_CONFIRM) {
                    val body = String(tryDerived, 1, tryDerived.size - 1, Charsets.UTF_8)
                    if (body.contains(phoneNonce) && body.contains(sas)) {
                        EdgeLinkCrypto.saveTrustedKey(this, pcId, derivedKey)
                        activeKey = derivedKey
                    }
                }
            }

            val sessionKey = activeKey ?: return
            EdgeLinkCrypto.writeEncryptedTcpFrame(out, sessionKey, 2, 0L, TCP_AUTH_OK, "{}".toByteArray())

            sock.soTimeout = 0
            sessionAuthenticated = true
            txCounter.set(1L)
            onStatusChanged?.invoke(true, pcName, null, currentHidTier())
            updateNotification("已安全连接至 $pcName (${currentHidTier()})")

            // 4. Spawn writer threads (control + video)
            val txLock = Any()
            val ctrlWriter = Thread({
                try {
                    while (running && sessionAuthenticated && !sock.isClosed) {
                        val (mt, pl) = ctrlTxQueue.take()
                        synchronized(txLock) {
                            EdgeLinkCrypto.writeEncryptedTcpFrame(out, sessionKey, 2, txCounter.getAndIncrement(), mt, pl)
                        }
                    }
                } catch (_: Throwable) {
                    try { sock.close() } catch (_: Throwable) {}
                }
            }, "EdgeFlow-EncCtrlTx").apply { isDaemon = true; start() }

            val videoWriter = Thread({
                try {
                    while (running && sessionAuthenticated && !sock.isClosed) {
                        val (mt, pl) = videoTxQueue.take()
                        synchronized(txLock) {
                            EdgeLinkCrypto.writeEncryptedTcpFrame(out, sessionKey, 2, txCounter.getAndIncrement(), mt, pl)
                        }
                    }
                } catch (_: Throwable) {
                    try { sock.close() } catch (_: Throwable) {}
                }
            }, "EdgeFlow-EncVideoTx").apply { isDaemon = true; start() }

            // 5. Reader loop
            while (running && !sock.isClosed) {
                val (msgType, payload) = EdgeLinkCrypto.readEncryptedTcpFrame(inp, sessionKey, 1)
                when (msgType) {
                    TCP_PING -> sendTcpFrame(TCP_PONG, payload)
                    TCP_KEY_IME_STATE -> {
                        if (payload.isNotEmpty()) {
                            val flags = payload[0].toInt() and 0xFF
                            onHostKeyState?.invoke((flags and 1) != 0, (flags and 2) != 0, (flags and 4) != 0)
                        }
                    }
                    TCP_CAM_CTRL -> onCamCtrlReceived?.invoke(String(payload, Charsets.UTF_8))
                    TCP_PLI_REQ -> onCamCtrlReceived?.invoke("{\"cmd\":\"pli\"}")
                    TCP_CLIPBOARD_SYNC -> writeAndroidClipboard(String(payload, Charsets.UTF_8))
                    TCP_NOTIFICATION -> {
                        val text = String(payload, Charsets.UTF_8)
                        val parts = text.split("|", limit = 2)
                        showIncomingNotification(parts.getOrElse(0) { "EdgeFlow" }, parts.getOrElse(1) { text })
                    }
                    TCP_L1_HID_INPUT -> onL1HidPacket?.invoke(payload)
                }
            }
            ctrlWriter.interrupt()
            videoWriter.interrupt()
        } catch (e: Throwable) {
            Log.d(TAG, "Session ended ($pcName): ${e.message}")
        } finally {
            sessionAuthenticated = false
            onStatusChanged?.invoke(false, pcName, null, currentHidTier())
            updateNotification("等待电脑自动重连...")
            try { sock.close() } catch (_: Throwable) {}
        }
    }

    private fun startTierProbeLoop() {
        Thread({
            var lastTier = ""
            while (running) {
                isDaemonAliveLocal = try {
                    Socket().use { s ->
                        s.connect(InetSocketAddress("127.0.0.1", 27183), 250)
                        true
                    }
                } catch (_: Throwable) {
                    false
                }
                val tier = currentHidTier()
                if (tier != lastTier) {
                    lastTier = tier
                    if (sessionAuthenticated) {
                        sendTcpFrame(TCP_TIER_UPDATE, tier.toByteArray(Charsets.UTF_8))
                    }
                }
                if (!isDaemonAliveLocal && hasWriteSecureSettings()) {
                    tryAutoReviveWirelessAdb()
                }
                try { Thread.sleep(2000) } catch (_: InterruptedException) { break }
            }
        }, "EdgeFlow-TierProbe").apply { isDaemon = true; start() }
    }

    private fun hasWriteSecureSettings(): Boolean {
        return checkSelfPermission(Manifest.permission.WRITE_SECURE_SETTINGS) == PackageManager.PERMISSION_GRANTED
    }

    private var lastAutoReviveMs = 0L
    private fun tryAutoReviveWirelessAdb() {
        val now = System.currentTimeMillis()
        if (now - lastAutoReviveMs < 15_000L) return
        lastAutoReviveMs = now
        try {
            Settings.Global.putInt(contentResolver, "adb_wifi_enabled", 1)
            discoverAdbConnectPort()
        } catch (e: Throwable) {
            Log.w(TAG, "Auto-revive adb_wifi_enabled failed: ${e.message}")
        }
    }

    private fun discoverAdbConnectPort() {
        val mgr = nsdManager ?: (getSystemService(Context.NSD_SERVICE) as? NsdManager)?.also { nsdManager = it } ?: return
        try {
            adbConnectDiscoveryListener?.let { try { mgr.stopServiceDiscovery(it) } catch (_: Throwable) {} }
            val listener = object : NsdManager.DiscoveryListener {
                override fun onDiscoveryStarted(regType: String) {}
                override fun onServiceFound(service: NsdServiceInfo) {
                    mgr.resolveService(service, object : NsdManager.ResolveListener {
                        override fun onResolveFailed(si: NsdServiceInfo, errorCode: Int) {}
                        override fun onServiceResolved(si: NsdServiceInfo) {
                            val port = si.port
                            if (port > 0 && sessionAuthenticated) {
                                sendTcpFrame(TCP_ADB_PORT_REPORT, port.toString().toByteArray(Charsets.UTF_8))
                            }
                        }
                    })
                }
                override fun onServiceLost(service: NsdServiceInfo) {}
                override fun onDiscoveryStopped(serviceType: String) {}
                override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {}
                override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
            }
            adbConnectDiscoveryListener = listener
            mgr.discoverServices("_adb-tls-connect._tcp.", NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (_: Throwable) {}
    }

    private fun registerNsdService() {
        try {
            val mgr = getSystemService(Context.NSD_SERVICE) as NsdManager
            nsdManager = mgr
            val info = NsdServiceInfo().apply {
                serviceName = "EdgeFlow-${identity.deviceId.take(6)}"
                serviceType = "_edgelink._tcp."
                port = CTRL_PORT
            }
            val listener = object : NsdManager.RegistrationListener {
                override fun onServiceRegistered(nsdServiceInfo: NsdServiceInfo) {}
                override fun onRegistrationFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {}
                override fun onServiceUnregistered(arg0: NsdServiceInfo) {}
                override fun onUnregistrationFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {}
            }
            nsdRegListener = listener
            mgr.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
        } catch (_: Throwable) {}
    }

    private fun unregisterNsd() {
        try { nsdRegListener?.let { nsdManager?.unregisterService(it) } } catch (_: Throwable) {}
        try { adbConnectDiscoveryListener?.let { nsdManager?.stopServiceDiscovery(it) } } catch (_: Throwable) {}
    }

    private fun registerNetworkCallback() {
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    if (!isDaemonAliveLocal && hasWriteSecureSettings()) {
                        tryAutoReviveWirelessAdb()
                    }
                }
            }
            netCallback = cb
            cm.registerNetworkCallback(NetworkRequest.Builder().build(), cb)
        } catch (_: Throwable) {}
    }

    private fun unregisterNetworkCallback() {
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
            netCallback?.let { cm.unregisterNetworkCallback(it) }
        } catch (_: Throwable) {}
    }

    private fun writeAndroidClipboard(text: String) {
        Handler(Looper.getMainLooper()).post {
            try {
                val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                cm.setPrimaryClip(ClipData.newPlainText("EdgeFlow", text))
            } catch (_: Throwable) {}
        }
    }

    private fun showIncomingNotification(title: String, body: String) {
        try {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                Notification.Builder(this, CHANNEL_ID)
            } else {
                @Suppress("DEPRECATION")
                Notification.Builder(this)
            }
            val n = builder
                .setContentTitle(title)
                .setContentText(body)
                .setSmallIcon(android.R.drawable.stat_notify_chat)
                .setAutoCancel(true)
                .build()
            nm.notify((System.currentTimeMillis() and 0x7FFF).toInt(), n)
        } catch (_: Throwable) {}
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val ch = NotificationChannel(CHANNEL_ID, "EdgeFlow 无线互联服务", NotificationManager.IMPORTANCE_LOW)
            nm.createNotificationChannel(ch)
        }
    }

    private fun updateNotification(text: String) {
        try {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            nm.notify(NOTIF_ID, buildNotification(text))
        } catch (_: Throwable) {}
    }

    private fun buildNotification(text: String): Notification {
        val pi = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java).apply { flags = Intent.FLAG_ACTIVITY_SINGLE_TOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        return builder
            .setContentTitle("EdgeFlow 2.0")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
            .setContentIntent(pi)
            .setOngoing(true)
            .build()
    }
}
