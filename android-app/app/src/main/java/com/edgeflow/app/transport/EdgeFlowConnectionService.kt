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
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.net.wifi.WifiNetworkSpecifier
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.util.DisplayMetrics
import android.util.Log
import android.view.WindowManager
import com.edgeflow.app.audio_streamer.AudioPlaybackService
import com.edgeflow.app.drop.FileDropReceiver
import com.edgeflow.app.pairing.ScanTicket
import com.edgeflow.app.ui.MainActivity
import com.edgeflow.app.ui.PairingActivity
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/**
 * EdgeLink/3 responder (foreground service).
 *
 * - UDP :27204 discovery responder and NSD `_edgelink._tcp.` advertisement (public info only).
 * - TCP :27210 control channel. Every connection runs the EdgeLink/3 handshake on its own; nothing
 *   it sends is acted upon until it is fully authenticated, and an unauthenticated connection can
 *   never disturb the live session.
 *   * Known PC (both sides trust each other's static key): silent mutual key confirmation.
 *   * Unknown PC (or the PC asks for re-verification): both screens pop up with the other device's
 *     details and their own 6-digit one-time code; each user types the code shown on the OTHER
 *     screen and taps "确认设备". The link exists only after both confirmations are verified.
 * - UDP :27212 real-time plane (HID, audio). Every datagram is AES-GCM sealed with a per-session key
 *   and checked against a replay window; the PC's UDP address is learned only from authenticated
 *   datagrams coming from the authenticated PC's IP.
 */
class EdgeFlowConnectionService : Service() {

    companion object {
        private const val TAG = "EdgeFlowConnSvc"
        private const val CHANNEL_ID = "edgeflow_conn_v3"
        private const val PAIR_CHANNEL_ID = "edgeflow_pairing_v3"
        private const val NOTIF_ID = 27210
        private const val PAIR_NOTIF_ID = 27211

        const val DISCOVERY_PORT = 27204
        const val CTRL_PORT = 27210
        const val UDP_PORT = 27212
        const val DISCOVER_MAGIC = "EDGELINK_DISCOVER_V3"

        const val PAIRING_TIMEOUT_MS = 180_000L
        const val MAX_CODE_ATTEMPTS = 5
        /** A scanned QR code is used for at most this long (the PC withdraws it after 5 min). */
        const val SCAN_TICKET_TTL_MS = 300_000L
        private const val IDLE_SHUTDOWN_MS = 5 * 60 * 1000L
        private const val MAX_CONCURRENT_HANDSHAKES = 4

        const val STREAM_UDP_HELLO = 0x00
        const val STREAM_HID_FORWARD = 0x01
        const val STREAM_HID_REVERSE = 0x02
        const val STREAM_AUDIO_PCM = 0x04

        const val TCP_CAM_CTRL = 0x20
        const val TCP_PLI_REQ = 0x21
        const val TCP_DRAG_FILE_START = 0x30
        const val TCP_DRAG_FILE_CHUNK = 0x31
        const val TCP_DRAG_FILE_COMMIT_DROP = 0x32
        const val TCP_DRAG_FILE_ABORT = 0x33
        const val TCP_PING = 0x40
        const val TCP_PONG = 0x41
        const val TCP_NOTIFICATION = 0x50
        const val TCP_CLIPBOARD_SYNC = 0x51
        const val TCP_HID_REVERSE = 0x52
        const val TCP_VIDEO_NALU = 0x53
        const val TCP_VIDEO_JPEG = 0x54
        const val TCP_CAM_ROTATE = 0x55
        const val TCP_KEY_IME_STATE = 0x56
        /** Reverse HID with the phone's send time: `[pts_us u64][HID payload]` (latency stats on the PC). */
        const val TCP_HID_REVERSE_TS = 0x57
        const val TCP_L1_HID_INPUT = 0x60
        const val TCP_TIER_UPDATE = 0x61
        const val TCP_ADB_PORT_REPORT = 0x62

        /** Copy on either side lands on the other side's clipboard. On by default. */
        const val PREF_CLIPBOARD_SYNC = "clipboard_sync"
        /** Longest clipboard text that is synced (characters), same as the PC. */
        private const val CLIP_MAX_CHARS = 128 * 1024

        fun clipboardSyncEnabled(ctx: Context): Boolean =
            ctx.getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE).getBoolean(PREF_CLIPBOARD_SYNC, true)

        /**
         * Sends the phone clipboard to the PC if it changed since the last sync. Android only lets the
         * foreground app or the default keyboard read the clipboard, so callers are MainActivity when
         * it gains focus, the EdgeFlow keyboard, and the service's change listener (which only fires
         * while one of those holds). Returns the text sent, or null.
         */
        fun pushPhoneClipboard(ctx: Context): String? {
            val svc = instance ?: return null
            if (!clipboardSyncEnabled(ctx)) return null
            val text = try {
                (ctx.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager)
                    .primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(ctx)?.toString()
            } catch (_: Throwable) {
                null
            }
            if (text.isNullOrEmpty() || text.length >= CLIP_MAX_CHARS || text == svc.lastClip) return null
            if (!sendTcpFrame(TCP_CLIPBOARD_SYNC, text.toByteArray(Charsets.UTF_8))) return null
            svc.lastClip = text
            return text
        }

        /** Explicitly sends text to the PC clipboard (used by ProcessText, Share, and Notification Sync). */
        fun sendClipboardText(ctx: Context, text: String): Boolean {
            val svc = instance ?: return false
            if (text.isEmpty() || text.length >= CLIP_MAX_CHARS) return false
            if (!sendTcpFrame(TCP_CLIPBOARD_SYNC, text.toByteArray(Charsets.UTF_8))) return false
            svc.lastClip = text
            return true
        }

        /** What the phone UI shows about the link to the PC. */
        data class LinkStatus(val connected: Boolean, val pcName: String, val tier: String, val sinceMs: Long)

        fun linkStatus(): LinkStatus {
            val svc = instance
            val s = svc?.active
            return if (svc != null && s != null && s.alive) {
                LinkStatus(true, s.pcName, currentHidTier(), svc.connectedAt)
            } else {
                LinkStatus(false, "", currentHidTier(), 0L)
            }
        }

        /** Opt-in: keep re-enabling wireless debugging (needs WRITE_SECURE_SETTINGS). Off by default. */
        const val PREF_AUTO_ADB_WIFI = "auto_revive_adb_wifi"

        @Volatile
        private var instance: EdgeFlowConnectionService? = null

        @Volatile
        var isAccessibilityActive: Boolean = false

        @Volatile
        var isDaemonAliveLocal: Boolean = false

        @Volatile
        var onL1HidPacket: ((ByteArray) -> Unit)? = null

        @Volatile
        var onStatusChanged: ((connected: Boolean, pcName: String, info: String?, tier: String) -> Unit)? = null

        @Volatile
        var onCamCtrlReceived: ((String) -> Unit)? = null

        @Volatile
        var onHostKeyState: ((capsOn: Boolean, chineseOn: Boolean, imeKnown: Boolean) -> Unit)? = null

        @Volatile
        var onDropStatus: ((String) -> Unit)? = null

        private val pendingPairing = AtomicReference<PendingPairing?>(null)

        /** The pairing request currently waiting for this phone's user, if any. */
        fun currentPairing(): PendingPairing? = pendingPairing.get()

        /** Scan-to-pair progress for the scanner screen: (message, finished, success). */
        @Volatile
        var onScanProgress: ((String, Boolean, Boolean) -> Unit)? = null

        @Volatile private var scanTicket: ScanTicket? = null
        @Volatile private var scanTicketExpiry = 0L
        @Volatile private var scanPcSeen = false

        /** Remembers a scanned QR code: the next scan-mode handshake from that PC uses it. */
        fun armScanTicket(t: ScanTicket) {
            scanTicket = t
            scanTicketExpiry = SystemClock.elapsedRealtime() + SCAN_TICKET_TTL_MS
            scanPcSeen = false
        }

        fun disarmScanTicket() {
            scanTicket = null
        }

        /** True if this phone already has a live session with the PC that showed [t]. */
        fun isConnectedTo(t: ScanTicket): Boolean {
            val svc = instance ?: return false
            val key = svc.activePcStatic ?: return false
            return svc.active?.alive == true && t.matches(key)
        }

        /** True once the PC from the scanned code has reached this phone. */
        fun scanPcSeen(): Boolean = scanPcSeen

        /** Joins the PC's hotspot from the scanned code (Android asks the user once). */
        fun joinPcHotspot(ssid: String, passphrase: String?): Boolean = instance?.joinHotspot(ssid, passphrase) ?: false

        @Volatile private var uiForeground = false
        @Volatile private var lastActiveElapsedMs = 0L

        fun onUiForegroundChanged(context: Context, foreground: Boolean) {
            uiForeground = foreground
            lastActiveElapsedMs = SystemClock.elapsedRealtime()
            if (foreground) {
                start(context)
                AudioPlaybackService.start(context)
            }
        }

        fun start(context: Context) {
            val intent = Intent(context, EdgeFlowConnectionService::class.java)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        /** Queues a frame on the authenticated session. Returns false when no session is live. */
        fun sendTcpFrame(msgType: Int, payload: ByteArray): Boolean {
            val s = instance?.active ?: return false
            return s.enqueue(msgType, payload)
        }

        /** Seals and sends one real-time datagram to the authenticated PC. */
        fun sendUdpStream(streamId: Int, flags: Int, ptsUs: Long, payload: ByteArray, off: Int = 0, len: Int = payload.size): Boolean {
            val svc = instance ?: return false
            val s = svc.active ?: return false
            val target = s.pcUdpAddr ?: return false
            val sock = svc.udpSocket ?: return false
            val pkt = s.udpTx.seal(streamId, flags, ptsUs, payload, off, len) ?: return false
            return try {
                sock.send(DatagramPacket(pkt, pkt.size, target))
                true
            } catch (_: Throwable) {
                false
            }
        }

        /** Monotonic µs clock shared by HID timestamps and PONG clock-sync replies. */
        fun nowUs(): Long = SystemClock.elapsedRealtimeNanos() / 1000L

        fun isTcpConnected(): Boolean = instance?.active?.alive == true

        fun localFingerprint(context: Context): String = EdgeLinkCrypto.loadOrCreateIdentity(context).fingerprint

        fun currentHidTier(): String = when {
            isDaemonAliveLocal -> "L2"
            isAccessibilityActive -> "L1"
            else -> "L0"
        }
    }

    // -----------------------------------------------------------------------
    // Pairing state shared with PairingActivity
    // -----------------------------------------------------------------------

    enum class PairState { WAITING_USER, WAITING_PC, PAIRED, FAILED }

    /**
     * One pairing request. [localCode] is shown on this phone (the PC user types it); the phone user
     * types the code shown on the PC. All methods are thread-safe.
     */
    inner class PendingPairing internal constructor(
        val pcName: String,
        val pcDeviceId: String,
        val pcFingerprint: String,
        val pcIp: String,
        val localCode: String,
        private val expectedPcCode: String,
        /** The PC asked for acoustic code exchange (off by default on the PC). */
        val acoustic: Boolean,
        private val sendConfirm: () -> Boolean,
        private val sendReject: () -> Unit
    ) {
        val createdAt = SystemClock.elapsedRealtime()
        @Volatile var state = PairState.WAITING_USER
            private set
        @Volatile var message: String = ""
            private set
        private val attempts = AtomicInteger(0)
        internal val localDecision = CountDownLatch(1)
        @Volatile internal var localAccepted = false

        fun attemptsLeft(): Int = MAX_CODE_ATTEMPTS - attempts.get()

        fun remainingMs(): Long = maxOf(0L, PAIRING_TIMEOUT_MS - (SystemClock.elapsedRealtime() - createdAt))

        /** Checks the typed PC code. Returns null on success, or an error to show. */
        fun confirm(typed: String): String? {
            if (state != PairState.WAITING_USER) return message.ifEmpty { "请求已结束" }
            if (!EdgeLinkCrypto.codeMatches(expectedPcCode, typed)) {
                val used = attempts.incrementAndGet()
                if (used >= MAX_CODE_ATTEMPTS) {
                    reject("验证码错误次数过多，已拒绝连接")
                    return message
                }
                return "验证码不正确，还可尝试 ${MAX_CODE_ATTEMPTS - used} 次"
            }
            state = PairState.WAITING_PC
            message = "已确认，等待电脑端输入本机验证码并确认..."
            if (!sendConfirm()) {
                finish(false, "连接已断开")
                return message
            }
            localAccepted = true
            localDecision.countDown()
            return null
        }

        fun reject(reason: String = "已拒绝该设备") {
            if (state == PairState.PAIRED || state == PairState.FAILED) return
            sendReject()
            finish(false, reason)
        }

        internal fun finish(ok: Boolean, msg: String) {
            if (state == PairState.PAIRED || state == PairState.FAILED) return
            message = msg
            state = if (ok) PairState.PAIRED else PairState.FAILED
            localDecision.countDown()
            pendingPairing.compareAndSet(this, null)
            cancelPairingNotification()
        }
    }

    // -----------------------------------------------------------------------
    // Authenticated session
    // -----------------------------------------------------------------------

    private inner class Session(
        val sock: Socket,
        val out: DataOutputStream,
        val sealer: EdgeLinkCrypto.TcpSealer,
        val udpTx: EdgeLinkCrypto.UdpSealer,
        val udpRx: EdgeLinkCrypto.UdpOpener,
        val pcIp: InetAddress,
        val pcName: String,
        val pcDeviceId: String
    ) {
        @Volatile var alive = true
        @Volatile var pcUdpAddr: SocketAddress? = null
        val ctrlQ = LinkedBlockingQueue<Pair<Int, ByteArray>>(512)
        val videoQ = LinkedBlockingQueue<Pair<Int, ByteArray>>(4)
        val drop = FileDropReceiver(this@EdgeFlowConnectionService) { msg -> onDropStatus?.invoke(msg) }

        fun enqueue(type: Int, payload: ByteArray): Boolean {
            if (!alive) return false
            if (type == TCP_VIDEO_NALU || type == TCP_VIDEO_JPEG) {
                while (videoQ.size >= 3) videoQ.poll()
                return videoQ.offer(type to payload)
            }
            if (!ctrlQ.offer(type to payload)) {
                ctrlQ.poll()
                return ctrlQ.offer(type to payload)
            }
            return true
        }

        fun close() {
            if (!alive) return
            alive = false
            try { sock.close() } catch (_: Throwable) {}
            ctrlQ.offer(-1 to ByteArray(0)) // wake writers
            videoQ.offer(-1 to ByteArray(0))
            drop.abortAll()
        }
    }

    @Volatile
    private var running = false
    @Volatile
    private var active: Session? = null
    @Volatile
    private var activePcStatic: ByteArray? = null
    @Volatile
    private var connectedAt = 0L
    /** Text last synced in either direction; a clipboard change equal to it is not echoed back. */
    @Volatile
    private var lastClip: String? = null
    private var clipListener: ClipboardManager.OnPrimaryClipChangedListener? = null
    private val handshakesInFlight = AtomicInteger(0)

    private var udpSocket: DatagramSocket? = null
    private var tcpServer: ServerSocket? = null
    private var discoverySocket: DatagramSocket? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var nsdManager: NsdManager? = null
    private var nsdRegListener: NsdManager.RegistrationListener? = null
    private var adbConnectDiscoveryListener: NsdManager.DiscoveryListener? = null
    private var netCallback: ConnectivityManager.NetworkCallback? = null

    private lateinit var identity: EdgeLinkCrypto.Identity

    override fun onCreate() {
        super.onCreate()
        instance = this
        running = true
        lastActiveElapsedMs = SystemClock.elapsedRealtime()
        identity = EdgeLinkCrypto.loadOrCreateIdentity(this)

        ensureNotificationChannels()
        val notif = buildNotification("等待电脑连接...")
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
        startUdpServer()
        startTcpControlServer()
        registerNsdService()
        registerNetworkCallback()
        startTierProbeLoop()
        try {
            val l = ClipboardManager.OnPrimaryClipChangedListener { pushPhoneClipboard(this) }
            (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).addPrimaryClipChangedListener(l)
            clipListener = l
        } catch (_: Throwable) {}
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_NOT_STICKY

    override fun onDestroy() {
        running = false
        active?.close()
        active = null
        pendingPairing.getAndSet(null)?.reject("服务已停止")
        if (instance === this) instance = null
        try { discoverySocket?.close() } catch (_: Throwable) {}
        try { udpSocket?.close() } catch (_: Throwable) {}
        try { tcpServer?.close() } catch (_: Throwable) {}
        unregisterNsd()
        unregisterNetworkCallback()
        clipListener?.let { l ->
            try { (getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).removePrimaryClipChangedListener(l) } catch (_: Throwable) {}
        }
        hotspotCallback?.let { cb ->
            try { getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(cb) } catch (_: Throwable) {}
        }
        hotspotCallback = null
        if (boundNetwork != null) {
            try { getSystemService(ConnectivityManager::class.java)?.bindProcessToNetwork(null) } catch (_: Throwable) {}
        }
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

    // -----------------------------------------------------------------------
    // Discovery (public information only: name, device id, static public key)
    // -----------------------------------------------------------------------

    private fun buildDiscoveryJson(): ByteArray = JSONObject().apply {
        put("proto", EdgeLinkCrypto.PROTO)
        put("device_id", identity.deviceId)
        put("name", Build.MODEL ?: "Android")
        put("pubkey", identity.pubkeyHex)
        put("edgeflow_ctrl_port", CTRL_PORT)
        put("edgeflow_udp_port", UDP_PORT)
        put("hid_tier", currentHidTier())
    }.toString().toByteArray(Charsets.UTF_8)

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
                while (running && discoverySocket === sock) {
                    try {
                        sock.receive(pkt)
                        val msg = String(pkt.data, 0, pkt.length, Charsets.UTF_8).trim()
                        if (msg == DISCOVER_MAGIC) {
                            val reply = buildDiscoveryJson()
                            sock.send(DatagramPacket(reply, reply.size, pkt.socketAddress))
                        }
                    } catch (_: Throwable) {
                        if (!running || discoverySocket !== sock || sock.isClosed) break
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "Discovery responder error: ${e.message}")
            }
        }, "EdgeFlow-Disc").apply { isDaemon = true; start() }
    }

    // -----------------------------------------------------------------------
    // UDP real-time plane
    // -----------------------------------------------------------------------

    private fun startUdpServer() {
        Thread({
            try {
                val sock = DatagramSocket(null).apply {
                    reuseAddress = true
                    bind(InetSocketAddress(UDP_PORT))
                }
                udpSocket = sock
                val buf = ByteArray(2048)
                val pkt = DatagramPacket(buf, buf.size)
                while (running && udpSocket === sock) {
                    try {
                        sock.receive(pkt)
                        val s = active ?: continue
                        if (!s.alive || pkt.address != s.pcIp) continue
                        val (hdr, payload) = s.udpRx.open(pkt.data, pkt.length) ?: continue
                        s.pcUdpAddr = pkt.socketAddress // learned from an authenticated datagram only
                        when (hdr.streamId) {
                            STREAM_UDP_HELLO -> {}
                            STREAM_HID_FORWARD -> onL1HidPacket?.invoke(payload)
                            STREAM_AUDIO_PCM -> AudioPlaybackService.pushAudioPacket(payload, payload.size)
                        }
                    } catch (_: Throwable) {
                        if (!running || udpSocket !== sock || sock.isClosed) break
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "UDP server error: ${e.message}")
            }
        }, "EdgeFlow-Udp").apply { isDaemon = true; start() }
    }

    // -----------------------------------------------------------------------
    // TCP control: handshake + session
    // -----------------------------------------------------------------------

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
                    if (handshakesInFlight.incrementAndGet() > MAX_CONCURRENT_HANDSHAKES) {
                        handshakesInFlight.decrementAndGet()
                        try { client.close() } catch (_: Throwable) {}
                        continue
                    }
                    Thread({ handleConnection(client) }, "EdgeFlow-Ctrl").apply {
                        isDaemon = true
                        start()
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "TCP control server error: ${e.message}")
            }
        }, "EdgeFlow-Tcp").apply { isDaemon = true; start() }
    }

    private fun queryDisplaySize(): Pair<Int, Int> = try {
        val wm = getSystemService(Context.WINDOW_SERVICE) as WindowManager
        val dm = DisplayMetrics()
        @Suppress("DEPRECATION")
        wm.defaultDisplay.getRealMetrics(dm)
        dm.widthPixels to dm.heightPixels
    } catch (_: Throwable) {
        1080 to 2400
    }

    private class Handshaked(
        val pcName: String,
        val pcStatic: ByteArray,
        val secrets: EdgeLinkCrypto.SessionSecrets,
        val sealer: EdgeLinkCrypto.TcpSealer,
        val opener: EdgeLinkCrypto.TcpOpener,
        val newlyPaired: Boolean,
        val viaScan: Boolean = false
    )

    private fun handleConnection(sock: Socket) {
        var session: Session? = null
        try {
            sock.tcpNoDelay = true
            sock.soTimeout = 10_000
            val inp = DataInputStream(BufferedInputStream(sock.getInputStream()))
            val out = DataOutputStream(BufferedOutputStream(sock.getOutputStream()))
            val hs = try {
                handshake(sock, inp, out)
            } finally {
                handshakesInFlight.decrementAndGet()
            } ?: return

            val sec = hs.secrets
            val s = Session(
                sock, out, hs.sealer,
                EdgeLinkCrypto.UdpSealer(sec.udpPhoneToPc),
                EdgeLinkCrypto.UdpOpener(sec.udpPcToPhone),
                sock.inetAddress, hs.pcName, EdgeLinkCrypto.deviceIdFromPub(hs.pcStatic)
            )
            session = s
            if (hs.newlyPaired) EdgeLinkCrypto.addTrusted(this, hs.pcName, hs.pcStatic)

            // Only a fully authenticated session may replace the live one.
            active?.close()
            active = s
            activePcStatic = hs.pcStatic
            connectedAt = System.currentTimeMillis()
            sock.soTimeout = 0
            onStatusChanged?.invoke(true, hs.pcName, null, currentHidTier())
            val ticket = scanTicket
            if (hs.viaScan || (ticket != null && ticket.matches(hs.pcStatic))) {
                scanTicket = null
                onScanProgress?.invoke("✅ 已与「${hs.pcName}」建立加密连接", true, true)
            }
            updateNotification("已加密连接至 ${hs.pcName} (${currentHidTier()})")
            if (!isDaemonAliveLocal && Settings.Global.getInt(contentResolver, "adb_wifi_enabled", 0) == 1) {
                discoverAdbConnectPort()
            }

            startWriter(s, s.ctrlQ, "EdgeFlow-CtrlTx", coalesceMoves = true)
            startWriter(s, s.videoQ, "EdgeFlow-VideoTx", coalesceMoves = false)
            readLoop(s, inp, hs.opener)
        } catch (e: Throwable) {
            Log.d(TAG, "Connection ended: ${e.message}")
        } finally {
            val s = session
            if (s != null) {
                s.close()
                if (active === s) {
                    active = null
                    lastActiveElapsedMs = SystemClock.elapsedRealtime()
                    onStatusChanged?.invoke(false, s.pcName, null, currentHidTier())
                    updateNotification("等待电脑自动重连...")
                }
            } else {
                try { sock.close() } catch (_: Throwable) {}
            }
        }
    }

    /** Runs EdgeLink/3 as the responder. Returns null if the PC is not (or not yet) authenticated. */
    private fun handshake(sock: Socket, inp: DataInputStream, out: DataOutputStream): Handshaked? {
        // 1. PC HELLO {static_pub, commit}
        val (t1, pcHelloRaw) = EdgeLinkCrypto.readHandshakeMsg(inp)
        if (t1 != EdgeLinkCrypto.MSG_HELLO) return null
        val pcHello = JSONObject(String(pcHelloRaw, Charsets.UTF_8))
        if (pcHello.optString("proto") != EdgeLinkCrypto.PROTO) return null
        val pcStatic = EdgeLinkCrypto.hexToKey32(pcHello.optString("static_pub")) ?: return null
        val commit = EdgeLinkCrypto.hexToKey32(pcHello.optString("commit")) ?: return null
        val pcName = pcHello.optString("name", "EdgeFlow-PC").take(64)
        val phoneTrusts = EdgeLinkCrypto.isTrusted(this, pcStatic)

        // 2. Phone HELLO {static_pub, eph_pub, trusts_peer, ...}
        val ephSecret = EdgeLinkCrypto.randomBytes(32)
        val ephPub = EdgeLinkCrypto.x25519Public(ephSecret)
        val (w, h) = queryDisplaySize()
        val phoneHello = JSONObject().apply {
            put("proto", EdgeLinkCrypto.PROTO)
            put("role", "phone")
            put("name", Build.MODEL ?: "Android")
            put("device_id", identity.deviceId)
            put("static_pub", identity.pubkeyHex)
            put("eph_pub", EdgeLinkCrypto.bytesToHex(ephPub))
            put("trusts_peer", phoneTrusts)
            put("hid_tier", currentHidTier())
            put("w", w)
            put("h", h)
        }.toString().toByteArray(Charsets.UTF_8)
        EdgeLinkCrypto.writeHandshakeMsg(out, EdgeLinkCrypto.MSG_HELLO, phoneHello)

        // 3. PC REVEAL {eph_pub, nonce, trusts_peer}: must open the commitment.
        val (t3, revealRaw) = EdgeLinkCrypto.readHandshakeMsg(inp)
        if (t3 != EdgeLinkCrypto.MSG_REVEAL) return null
        val reveal = JSONObject(String(revealRaw, Charsets.UTF_8))
        val pcEph = EdgeLinkCrypto.hexToKey32(reveal.optString("eph_pub")) ?: return null
        val nonce = EdgeLinkCrypto.hexToBytes(reveal.optString("nonce"))?.takeIf { it.size == 16 } ?: return null
        if (!java.security.MessageDigest.isEqual(EdgeLinkCrypto.commitment(pcEph, nonce), commit)) return null
        val pcTrusts = reveal.optBoolean("trusts_peer", false)

        val th = EdgeLinkCrypto.transcriptHash(pcHelloRaw, phoneHello, revealRaw)
        val dhEe = EdgeLinkCrypto.x25519(ephSecret, pcEph) ?: return null
        val dhSs = EdgeLinkCrypto.x25519(identity.secret, pcStatic) ?: return null
        ephSecret.fill(0)
        val sec = EdgeLinkCrypto.deriveSession(dhEe, dhSs, th)
        dhEe.fill(0); dhSs.fill(0)
        val sealer = EdgeLinkCrypto.TcpSealer(sec.tcpPhoneToPc, EdgeLinkCrypto.DIR_PHONE_TO_PC)
        val opener = EdgeLinkCrypto.TcpOpener(sec.tcpPcToPhone, EdgeLinkCrypto.DIR_PC_TO_PHONE)

        if (pcTrusts && phoneTrusts) {
            // Silent reconnect: both sides prove they hold the keys they were paired with.
            val (t, mac) = opener.readFrame(inp)
            if (t != EdgeLinkCrypto.MSG_AUTH_CONFIRM ||
                !EdgeLinkCrypto.verifyConfirmMac(sec.confirmPc, th, "trusted", mac)
            ) return null
            sealer.writeFrame(out, EdgeLinkCrypto.MSG_AUTH_CONFIRM, EdgeLinkCrypto.confirmMac(sec.confirmPhone, th, "trusted"))
            return Handshaked(pcName, pcStatic, sec, sealer, opener, newlyPaired = false)
        }

        if (pcHello.optBoolean("scan", false)) {
            return scanHandshake(pcName, pcStatic, sec, th, sealer, opener, sock, inp, out)
        }

        // Two-sided pairing. Only one pairing prompt at a time.
        val pairing = PendingPairing(
            pcName = pcName,
            pcDeviceId = EdgeLinkCrypto.deviceIdFromPub(pcStatic),
            pcFingerprint = EdgeLinkCrypto.fingerprint(pcStatic),
            pcIp = sock.inetAddress?.hostAddress ?: "?",
            localCode = sec.codePhone,
            expectedPcCode = sec.codePc,
            acoustic = pcHello.optBoolean("acoustic", false),
            sendConfirm = {
                try {
                    sealer.writeFrame(out, EdgeLinkCrypto.MSG_PAIR_CONFIRM, EdgeLinkCrypto.confirmMac(sec.confirmPhone, th, "paired"))
                    true
                } catch (_: Throwable) {
                    false
                }
            },
            sendReject = {
                try { sealer.writeFrame(out, EdgeLinkCrypto.MSG_PAIR_REJECT, ByteArray(0)) } catch (_: Throwable) {}
                try { sock.close() } catch (_: Throwable) {}
            }
        )
        if (!pendingPairing.compareAndSet(null, pairing)) {
            try { sealer.writeFrame(out, EdgeLinkCrypto.MSG_PAIR_REJECT, ByteArray(0)) } catch (_: Throwable) {}
            return null
        }
        try {
            showPairingPrompt(pairing)
            sock.soTimeout = PAIRING_TIMEOUT_MS.toInt()
            // The PC's decision arrives whenever its user acts; read it while ours is pending.
            val (t, mac) = try {
                opener.readFrame(inp)
            } catch (e: Throwable) {
                pairing.finish(false, if (pairing.state == PairState.FAILED) pairing.message else "电脑端已断开或超时")
                return null
            }
            if (t != EdgeLinkCrypto.MSG_PAIR_CONFIRM || !EdgeLinkCrypto.verifyConfirmMac(sec.confirmPc, th, "paired", mac)) {
                pairing.finish(false, if (t == EdgeLinkCrypto.MSG_PAIR_REJECT) "电脑端拒绝了连接" else "验证失败")
                return null
            }
            if (!pairing.localDecision.await(pairing.remainingMs(), TimeUnit.MILLISECONDS) || !pairing.localAccepted) {
                pairing.reject("确认超时")
                return null
            }
            pairing.finish(true, "配对成功，已建立加密连接")
            return Handshaked(pcName, pcStatic, sec, sealer, opener, newlyPaired = true)
        } finally {
            if (pairing.state != PairState.PAIRED) pairing.finish(false, pairing.message.ifEmpty { "连接未建立" })
        }
    }

    /**
     * Scan-to-pair (the PC is showing a QR code). Only a phone holding a ticket for this exact PC
     * key answers; it proves it read the PC screen with a MAC over the transcript and the ticket's
     * token. Any other phone declines silently, without prompting its user.
     */
    private fun scanHandshake(
        pcName: String,
        pcStatic: ByteArray,
        sec: EdgeLinkCrypto.SessionSecrets,
        th: ByteArray,
        sealer: EdgeLinkCrypto.TcpSealer,
        opener: EdgeLinkCrypto.TcpOpener,
        sock: Socket,
        inp: DataInputStream,
        out: DataOutputStream,
    ): Handshaked? {
        val ticket = scanTicket?.takeIf { SystemClock.elapsedRealtime() < scanTicketExpiry && it.matches(pcStatic) }
        if (ticket == null) {
            try { sealer.writeFrame(out, EdgeLinkCrypto.MSG_PAIR_REJECT, ByteArray(0)) } catch (_: Throwable) {}
            return null
        }
        scanPcSeen = true
        onScanProgress?.invoke("已找到电脑「$pcName」，扫码验证通过。\n请在电脑弹窗中点击「确认设备」…", false, false)
        sealer.writeFrame(out, EdgeLinkCrypto.MSG_PAIR_CONFIRM, EdgeLinkCrypto.confirmMac(sec.confirmPhone, th, ticket.scanPurpose()))
        sock.soTimeout = PAIRING_TIMEOUT_MS.toInt()
        val (t, mac) = try {
            opener.readFrame(inp)
        } catch (_: Throwable) {
            onScanProgress?.invoke("电脑端未确认或已断开，可重新扫码", true, false)
            return null
        }
        if (t != EdgeLinkCrypto.MSG_PAIR_CONFIRM || !EdgeLinkCrypto.verifyConfirmMac(sec.confirmPc, th, "paired", mac)) {
            onScanProgress?.invoke(if (t == EdgeLinkCrypto.MSG_PAIR_REJECT) "电脑端拒绝了连接" else "验证失败", true, false)
            return null
        }
        return Handshaked(pcName, pcStatic, sec, sealer, opener, newlyPaired = true, viaScan = true)
    }

    // -----------------------------------------------------------------------
    // Joining the PC hotspot from a scanned code
    // -----------------------------------------------------------------------

    private var hotspotCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile private var boundNetwork: Network? = null

    /**
     * Connects to the PC's hotspot as a local-only network (WifiNetworkSpecifier; Android shows a
     * one-time "connect to device" prompt) and binds this app's sockets to it, so discovery replies
     * and real-time UDP go out over the hotspot rather than mobile data.
     */
    private fun joinHotspot(ssid: String, passphrase: String?): Boolean {
        val cm = getSystemService(ConnectivityManager::class.java) ?: return false
        hotspotCallback?.let { try { cm.unregisterNetworkCallback(it) } catch (_: Throwable) {} }
        hotspotCallback = null
        return try {
            val spec = WifiNetworkSpecifier.Builder().setSsid(ssid).apply {
                if (!passphrase.isNullOrEmpty()) setWpa2Passphrase(passphrase)
            }.build()
            val req = NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .setNetworkSpecifier(spec)
                .build()
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    bindToNetwork(network)
                    onScanProgress?.invoke("已连接电脑热点「$ssid」，等待电脑连接…", false, false)
                }

                override fun onLost(network: Network) {
                    if (boundNetwork == network) bindToNetwork(null)
                }

                override fun onUnavailable() {
                    onScanProgress?.invoke("未能连接热点「$ssid」。请在系统 WLAN 设置中手动连接后重新扫码", true, false)
                }
            }
            cm.requestNetwork(req, cb, 60_000)
            hotspotCallback = cb
            true
        } catch (e: Throwable) {
            Log.w(TAG, "joinHotspot failed: ${e.message}")
            false
        }
    }

    private fun bindToNetwork(network: Network?) {
        val cm = getSystemService(ConnectivityManager::class.java) ?: return
        try { cm.bindProcessToNetwork(network) } catch (_: Throwable) {}
        boundNetwork = network
        // UDP sockets take their network when created: recreate them on the new one.
        try { discoverySocket?.close() } catch (_: Throwable) {}
        try { udpSocket?.close() } catch (_: Throwable) {}
        if (running) {
            startDiscoveryResponder()
            startUdpServer()
        }
    }

    private fun startWriter(s: Session, q: LinkedBlockingQueue<Pair<Int, ByteArray>>, name: String, coalesceMoves: Boolean) {
        Thread({
            try {
                var pendingNext: Pair<Int, ByteArray>? = null
                while (running && s.alive) {
                    var item = pendingNext ?: q.take()
                    pendingNext = null
                    if (item.first < 0) break
                    if (coalesceMoves && isMove(item)) {
                        // Merge queued relative moves so a congested link never builds a backlog.
                        // The merged event keeps the OLDEST timestamp: latency stats stay honest.
                        val bb = ByteBuffer.wrap(item.second).order(ByteOrder.BIG_ENDIAN)
                        val pts = bb.long
                        bb.get()
                        var dx = bb.float
                        var dy = bb.float
                        while (true) {
                            val next = q.poll() ?: break
                            if (isMove(next)) {
                                val nb = ByteBuffer.wrap(next.second).order(ByteOrder.BIG_ENDIAN)
                                nb.long
                                nb.get()
                                dx += nb.float
                                dy += nb.float
                            } else {
                                pendingNext = next
                                break
                            }
                        }
                        item = TCP_HID_REVERSE_TS to ByteBuffer.allocate(17).order(ByteOrder.BIG_ENDIAN)
                            .putLong(pts).put(0x01.toByte()).putFloat(dx).putFloat(dy).array()
                    } else if (item.first == TCP_PONG && item.second.size == 16) {
                        // Clock sync: t3 = the moment the reply actually leaves.
                        item = TCP_PONG to ByteBuffer.allocate(24).put(item.second).putLong(nowUs()).array()
                    }
                    s.sealer.writeFrame(s.out, item.first, item.second)
                }
            } catch (_: Throwable) {
            } finally {
                s.close()
            }
        }, name).apply { isDaemon = true; start() }
    }

    private fun isMove(item: Pair<Int, ByteArray>): Boolean =
        item.first == TCP_HID_REVERSE_TS && item.second.size == 17 && item.second[8] == 0x01.toByte()

    private fun readLoop(s: Session, inp: DataInputStream, opener: EdgeLinkCrypto.TcpOpener) {
        while (running && s.alive) {
            val (msgType, payload) = opener.readFrame(inp)
            val t2 = nowUs()
            when (msgType) {
                // PONG = t1 || t2 (receive) || t3 (appended by the writer when it is sent).
                TCP_PING -> s.enqueue(TCP_PONG, if (payload.size == 8) payload + ByteBuffer.allocate(8).putLong(t2).array() else payload)
                TCP_KEY_IME_STATE -> if (payload.isNotEmpty()) {
                    val flags = payload[0].toInt() and 0xFF
                    onHostKeyState?.invoke((flags and 1) != 0, (flags and 2) != 0, (flags and 4) != 0)
                }
                TCP_CAM_CTRL -> onCamCtrlReceived?.invoke(String(payload, Charsets.UTF_8))
                TCP_PLI_REQ -> onCamCtrlReceived?.invoke("{\"cmd\":\"pli\"}")
                TCP_CLIPBOARD_SYNC -> {
                    val text = String(payload, Charsets.UTF_8)
                    if (text.isNotEmpty() && clipboardSyncEnabled(this)) writeAndroidClipboard(text)
                }
                TCP_NOTIFICATION -> {
                    val text = String(payload, Charsets.UTF_8)
                    val parts = text.split("|", limit = 2)
                    showIncomingNotification(parts.getOrElse(0) { "EdgeFlow" }.take(80), parts.getOrElse(1) { text }.take(500))
                }
                TCP_L1_HID_INPUT -> onL1HidPacket?.invoke(payload)
                TCP_DRAG_FILE_START, TCP_DRAG_FILE_CHUNK, TCP_DRAG_FILE_COMMIT_DROP, TCP_DRAG_FILE_ABORT ->
                    s.drop.handleFrame(msgType, payload)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Pairing UI hand-off
    // -----------------------------------------------------------------------

    private fun showPairingPrompt(p: PendingPairing) {
        val intent = Intent(this, PairingActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }
        // A heads-up / full-screen notification works even when the app is in the background
        // (Android blocks direct activity starts from background services).
        try {
            val pi = PendingIntent.getActivity(this, 1, intent, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val n = notificationBuilder(PAIR_CHANNEL_ID)
                .setContentTitle("新电脑请求连接：${p.pcName}")
                .setContentText("点击查看验证码并确认设备 (指纹 ${p.pcFingerprint})")
                .setSmallIcon(android.R.drawable.ic_lock_lock)
                .setCategory(Notification.CATEGORY_CALL)
                .setContentIntent(pi)
                .setFullScreenIntent(pi, true)
                .setAutoCancel(true)
                .build()
            nm.notify(PAIR_NOTIF_ID, n)
        } catch (_: Throwable) {}
        try { startActivity(intent) } catch (_: Throwable) {}
    }

    private fun cancelPairingNotification() {
        try {
            (getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager).cancel(PAIR_NOTIF_ID)
        } catch (_: Throwable) {}
    }

    // -----------------------------------------------------------------------
    // HID tier probe & optional wireless-ADB keep-alive
    // -----------------------------------------------------------------------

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
                    sendTcpFrame(TCP_TIER_UPDATE, tier.toByteArray(Charsets.UTF_8))
                }
                if (!isDaemonAliveLocal && autoReviveEnabled()) tryAutoReviveWirelessAdb()
                val busy = active?.alive == true || uiForeground || pendingPairing.get() != null || scanTicket != null
                if (busy) {
                    lastActiveElapsedMs = SystemClock.elapsedRealtime()
                } else if (SystemClock.elapsedRealtime() - lastActiveElapsedMs >= IDLE_SHUTDOWN_MS) {
                    Log.i(TAG, "Idle >5min without PC connection; stopping background services to save battery")
                    AudioPlaybackService.stop(this@EdgeFlowConnectionService)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                        stopForeground(STOP_FOREGROUND_REMOVE)
                    } else {
                        @Suppress("DEPRECATION")
                        stopForeground(true)
                    }
                    stopSelf()
                    break
                }
                try { Thread.sleep(2000) } catch (_: InterruptedException) { break }
            }
        }, "EdgeFlow-TierProbe").apply { isDaemon = true; start() }
    }

    private fun autoReviveEnabled(): Boolean =
        checkSelfPermission(Manifest.permission.WRITE_SECURE_SETTINGS) == PackageManager.PERMISSION_GRANTED &&
            getSharedPreferences("edgeflow_prefs", Context.MODE_PRIVATE).getBoolean(PREF_AUTO_ADB_WIFI, false)

    private var lastAutoReviveMs = 0L
    private fun tryAutoReviveWirelessAdb() {
        val now = System.currentTimeMillis()
        if (now - lastAutoReviveMs < 60_000L) return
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
                    @Suppress("DEPRECATION")
                    mgr.resolveService(service, object : NsdManager.ResolveListener {
                        override fun onResolveFailed(si: NsdServiceInfo, errorCode: Int) {}
                        override fun onServiceResolved(si: NsdServiceInfo) {
                            if (si.port > 0) sendTcpFrame(TCP_ADB_PORT_REPORT, si.port.toString().toByteArray(Charsets.UTF_8))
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
                    if (!isDaemonAliveLocal && autoReviveEnabled()) tryAutoReviveWirelessAdb()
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

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    private fun writeAndroidClipboard(text: String) {
        lastClip = text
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
            val n = notificationBuilder(CHANNEL_ID)
                .setContentTitle(title)
                .setContentText(body)
                .setSmallIcon(android.R.drawable.stat_notify_chat)
                .setAutoCancel(true)
                .build()
            nm.notify((System.currentTimeMillis() and 0x7FFF).toInt(), n)
        } catch (_: Throwable) {}
    }

    private fun notificationBuilder(channel: String): Notification.Builder =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, channel)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }

    private fun ensureNotificationChannels() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            nm.createNotificationChannel(NotificationChannel(CHANNEL_ID, "EdgeFlow 无线互联服务", NotificationManager.IMPORTANCE_LOW))
            nm.createNotificationChannel(NotificationChannel(PAIR_CHANNEL_ID, "EdgeFlow 设备配对验证", NotificationManager.IMPORTANCE_HIGH))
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
        val clipIntent = Intent(this, com.edgeflow.app.ui.ClipboardSyncActivity::class.java).apply {
            action = com.edgeflow.app.ui.ClipboardSyncActivity.ACTION_SYNC_CLIPBOARD
            flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_NO_ANIMATION
        }
        val clipPi = PendingIntent.getActivity(
            this, 27215, clipIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        val clipAction = Notification.Action.Builder(
            android.R.drawable.ic_menu_share,
            "同步剪贴板",
            clipPi
        ).build()
        return notificationBuilder(CHANNEL_ID)
            .setContentTitle("EdgeFlow")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
            .setContentIntent(pi)
            .addAction(clipAction)
            .setOngoing(true)
            .build()
    }
}
