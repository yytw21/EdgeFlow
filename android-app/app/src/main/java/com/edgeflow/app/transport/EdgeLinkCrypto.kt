package com.edgeflow.app.transport

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.bouncycastle.math.ec.rfc7748.X25519
import org.json.JSONArray
import org.json.JSONObject
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.EOFException
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicIntegerArray
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.Mac
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * EdgeLink/3 cryptography, wire-compatible with `crates/edgeflow-protocol/src/secure.rs`:
 * X25519 (BouncyCastle, constant time) + commit/reveal handshake, HKDF-SHA256 key schedule,
 * per-side 6-digit one-time codes, AES-256-GCM TCP frames with strict counters and UDP
 * datagrams with a sliding replay window. There is no plaintext fallback anywhere.
 */
object EdgeLinkCrypto {

    const val PROTO = "edgelink/3"
    const val TAG_LEN = 16
    const val MAX_HANDSHAKE_MSG = 16 * 1024
    const val MAX_SECURE_FRAME = 4 * 1024 * 1024

    const val MSG_HELLO = 0x01
    const val MSG_PAIR_CONFIRM = 0x02
    const val MSG_AUTH_CONFIRM = 0x03
    const val MSG_REVEAL = 0x05
    const val MSG_PAIR_REJECT = 0x06

    const val DIR_PC_TO_PHONE = 1
    const val DIR_PHONE_TO_PC = 2

    const val UDP_MAGIC = 0xEF20
    const val UDP_HEADER_LEN = 16
    const val FLAG_ENCRYPTED = 0x08

    private val rng = SecureRandom()

    // -----------------------------------------------------------------------
    // Basics
    // -----------------------------------------------------------------------

    fun randomBytes(n: Int): ByteArray = ByteArray(n).also { rng.nextBytes(it) }

    fun bytesToHex(bytes: ByteArray): String {
        val hex = "0123456789abcdef"
        val sb = StringBuilder(bytes.size * 2)
        for (b in bytes) {
            val v = b.toInt() and 0xFF
            sb.append(hex[v ushr 4]).append(hex[v and 0x0F])
        }
        return sb.toString()
    }

    fun hexToBytes(hex: String): ByteArray? {
        val clean = hex.trim()
        if (clean.length % 2 != 0) return null
        val out = ByteArray(clean.length / 2)
        for (i in out.indices) {
            val hi = clean[i * 2].digitToIntOrNull(16) ?: return null
            val lo = clean[i * 2 + 1].digitToIntOrNull(16) ?: return null
            out[i] = ((hi shl 4) or lo).toByte()
        }
        return out
    }

    fun hexToKey32(hex: String): ByteArray? = hexToBytes(hex)?.takeIf { it.size == 32 }

    fun sha256(vararg parts: ByteArray): ByteArray {
        val md = MessageDigest.getInstance("SHA-256")
        for (p in parts) md.update(p)
        return md.digest()
    }

    private fun hmac(key: ByteArray, vararg parts: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key, "HmacSHA256"))
        for (p in parts) mac.update(p)
        return mac.doFinal()
    }

    private fun ascii(s: String) = s.toByteArray(Charsets.US_ASCII)

    // -----------------------------------------------------------------------
    // X25519 & identities
    // -----------------------------------------------------------------------

    fun x25519Public(secret: ByteArray): ByteArray =
        ByteArray(32).also { X25519.scalarMultBase(secret, 0, it, 0) }

    /** Returns null for low-order peer points (all-zero shared secret). */
    fun x25519(secret: ByteArray, peerPub: ByteArray): ByteArray? {
        val out = ByteArray(32)
        return if (X25519.calculateAgreement(secret, 0, peerPub, 0, out, 0)) out else null
    }

    fun deviceIdFromPub(pub: ByteArray): String = bytesToHex(sha256(pub).copyOf(8))

    fun fingerprint(pub: ByteArray): String {
        val h = bytesToHex(sha256(pub).copyOf(6)).uppercase()
        return "${h.substring(0, 4)}-${h.substring(4, 8)}-${h.substring(8, 12)}"
    }

    fun commitment(ephPub: ByteArray, nonce: ByteArray): ByteArray =
        sha256(ascii("EdgeLink/3 commit"), ephPub, nonce)

    fun transcriptHash(pcHello: ByteArray, phoneHello: ByteArray, reveal: ByteArray): ByteArray {
        val md = MessageDigest.getInstance("SHA-256")
        md.update(ascii("EdgeLink/3 transcript"))
        for (p in arrayOf(pcHello, phoneHello, reveal)) {
            md.update(ByteBuffer.allocate(4).putInt(p.size).array())
            md.update(p)
        }
        return md.digest()
    }

    // -----------------------------------------------------------------------
    // Key schedule (RFC 5869 HKDF-SHA256)
    // -----------------------------------------------------------------------

    class SessionSecrets(
        val th: ByteArray,
        val tcpPcToPhone: ByteArray,
        val tcpPhoneToPc: ByteArray,
        val udpPcToPhone: ByteArray,
        val udpPhoneToPc: ByteArray,
        val confirmPc: ByteArray,
        val confirmPhone: ByteArray,
        /** Shown on the PC; the phone user types it. */
        val codePc: String,
        /** Shown on the phone; the PC user types it. */
        val codePhone: String
    )

    private fun hkdfExpand(prk: ByteArray, info: String, len: Int): ByteArray {
        val out = ByteArray(len)
        var t = ByteArray(0)
        var pos = 0
        var counter = 1
        while (pos < len) {
            t = hmac(prk, t, ascii(info), byteArrayOf(counter.toByte()))
            val n = minOf(t.size, len - pos)
            System.arraycopy(t, 0, out, pos, n)
            pos += n
            counter++
        }
        return out
    }

    private fun sixDigits(b: ByteArray): String =
        String.format("%06d", java.lang.Long.remainderUnsigned(ByteBuffer.wrap(b).long, 1_000_000L))

    fun deriveSession(dhEe: ByteArray, dhSs: ByteArray, th: ByteArray): SessionSecrets {
        val prk = hmac(th, dhEe, dhSs) // HKDF-Extract(salt = th, ikm = dhEe || dhSs)
        return SessionSecrets(
            th = th,
            tcpPcToPhone = hkdfExpand(prk, "edgelink3 tcp pc->phone", 32),
            tcpPhoneToPc = hkdfExpand(prk, "edgelink3 tcp phone->pc", 32),
            udpPcToPhone = hkdfExpand(prk, "edgelink3 udp pc->phone", 32),
            udpPhoneToPc = hkdfExpand(prk, "edgelink3 udp phone->pc", 32),
            confirmPc = hkdfExpand(prk, "edgelink3 confirm pc", 32),
            confirmPhone = hkdfExpand(prk, "edgelink3 confirm phone", 32),
            codePc = sixDigits(hkdfExpand(prk, "edgelink3 code pc", 8)),
            codePhone = sixDigits(hkdfExpand(prk, "edgelink3 code phone", 8))
        )
    }

    fun confirmMac(key: ByteArray, th: ByteArray, purpose: String): ByteArray = hmac(key, th, ascii(purpose))

    fun verifyConfirmMac(key: ByteArray, th: ByteArray, purpose: String, tag: ByteArray): Boolean =
        MessageDigest.isEqual(confirmMac(key, th, purpose), tag)

    /** Constant-time comparison of a typed code (spaces ignored). */
    fun codeMatches(expected: String, typed: String): Boolean {
        val t = typed.filterNot { it.isWhitespace() }.toByteArray(Charsets.US_ASCII)
        return MessageDigest.isEqual(expected.toByteArray(Charsets.US_ASCII), t)
    }

    // -----------------------------------------------------------------------
    // Plain handshake framing: [len:4][type:1][payload]
    // -----------------------------------------------------------------------

    fun writeHandshakeMsg(out: DataOutputStream, type: Int, payload: ByteArray) {
        if (payload.size + 1 > MAX_HANDSHAKE_MSG) throw IOException("handshake message too large")
        out.writeInt(payload.size + 1)
        out.writeByte(type)
        out.write(payload)
        out.flush()
    }

    fun readHandshakeMsg(inp: DataInputStream): Pair<Int, ByteArray> {
        val len = inp.readInt()
        if (len < 1 || len > MAX_HANDSHAKE_MSG) throw IOException("bad handshake length")
        val type = inp.readUnsignedByte()
        val payload = ByteArray(len - 1)
        inp.readFully(payload)
        return type to payload
    }

    // -----------------------------------------------------------------------
    // AES-256-GCM
    // -----------------------------------------------------------------------

    private val gcm = ThreadLocal.withInitial { Cipher.getInstance("AES/GCM/NoPadding") }

    private fun seal(key: ByteArray, nonce: ByteArray, aad: ByteArray, plain: ByteArray, off: Int, len: Int): ByteArray {
        val c = gcm.get()!!
        c.init(Cipher.ENCRYPT_MODE, SecretKeySpec(key, "AES"), GCMParameterSpec(TAG_LEN * 8, nonce))
        c.updateAAD(aad)
        return c.doFinal(plain, off, len)
    }

    private fun open(key: ByteArray, nonce: ByteArray, aad: ByteArray, ct: ByteArray, off: Int, len: Int): ByteArray? =
        try {
            val c = gcm.get()!!
            c.init(Cipher.DECRYPT_MODE, SecretKeySpec(key, "AES"), GCMParameterSpec(TAG_LEN * 8, nonce))
            c.updateAAD(aad)
            c.doFinal(ct, off, len)
        } catch (_: Exception) {
            null
        }

    private fun tcpNonce(dir: Int, ctr: Long): ByteArray =
        ByteBuffer.allocate(12).order(ByteOrder.BIG_ENDIAN).putInt(dir).putLong(ctr).array()

    /** Frame: [len:4][ctr:8][GCM(type || payload) || tag], AAD = len || ctr. */
    class TcpSealer(private val key: ByteArray, private val dir: Int) {
        private var nextCtr = 0L

        @Synchronized
        fun writeFrame(out: DataOutputStream, type: Int, payload: ByteArray) {
            val ctr = nextCtr++
            val bodyLen = 8 + 1 + payload.size + TAG_LEN
            if (bodyLen > MAX_SECURE_FRAME) throw IOException("frame too large")
            val aad = ByteBuffer.allocate(12).putInt(bodyLen).putLong(ctr).array()
            val plain = ByteArray(1 + payload.size)
            plain[0] = type.toByte()
            System.arraycopy(payload, 0, plain, 1, payload.size)
            val ct = seal(key, tcpNonce(dir, ctr), aad, plain, 0, plain.size)
            plain.fill(0)
            out.write(aad)
            out.write(ct)
            out.flush()
        }
    }

    class TcpOpener(private val key: ByteArray, private val dir: Int) {
        private var nextCtr = 0L

        /** Throws on tampering, replay, reordering or any non-encrypted frame. */
        fun readFrame(inp: DataInputStream): Pair<Int, ByteArray> {
            val aad = ByteArray(12)
            inp.readFully(aad)
            val bb = ByteBuffer.wrap(aad)
            val bodyLen = bb.int
            val ctr = bb.long
            if (bodyLen < 8 + 1 + TAG_LEN || bodyLen > MAX_SECURE_FRAME) throw IOException("bad frame length")
            if (ctr != nextCtr) throw IOException("unexpected frame counter (replay or reorder)")
            val ct = ByteArray(bodyLen - 8)
            inp.readFully(ct)
            val plain = open(key, tcpNonce(dir, ctr), aad, ct, 0, ct.size)
                ?: throw IOException("frame authentication failed")
            nextCtr++
            return (plain[0].toInt() and 0xFF) to plain.copyOfRange(1, plain.size)
        }
    }

    private fun udpNonce(streamId: Int, seq: Int): ByteArray {
        val n = ByteArray(12)
        n[0] = 'E'.code.toByte(); n[1] = 'F'.code.toByte(); n[2] = 'U'.code.toByte()
        n[3] = streamId.toByte()
        ByteBuffer.wrap(n, 8, 4).putInt(seq)
        return n
    }

    class UdpHeader(val streamId: Int, val flags: Int, val seq: Int, val ptsUs: Long)

    /** Datagram: header(16, FLAG_ENCRYPTED, used as AAD) || GCM(payload) || tag. Thread-safe. */
    class UdpSealer(private val key: ByteArray) {
        private val seqs = AtomicIntegerArray(16)

        fun seal(streamId: Int, flags: Int, ptsUs: Long, payload: ByteArray, off: Int = 0, len: Int = payload.size): ByteArray? {
            val seq = seqs.incrementAndGet(streamId and 0x0F)
            if (seq == -1) return null // would wrap: reconnect for new keys
            val hdr = ByteBuffer.allocate(UDP_HEADER_LEN).order(ByteOrder.BIG_ENDIAN)
                .putShort(UDP_MAGIC.toShort())
                .put(streamId.toByte())
                .put((flags or FLAG_ENCRYPTED).toByte())
                .putInt(seq)
                .putLong(ptsUs)
                .array()
            val ct = seal(key, udpNonce(streamId, seq), hdr, payload, off, len)
            return hdr + ct
        }
    }

    class UdpOpener(private val key: ByteArray) {
        private val max = LongArray(16)
        private val bitmap = LongArray(16)

        @Synchronized
        fun open(pkt: ByteArray, len: Int): Pair<UdpHeader, ByteArray>? {
            if (len < UDP_HEADER_LEN + TAG_LEN) return null
            val bb = ByteBuffer.wrap(pkt, 0, UDP_HEADER_LEN).order(ByteOrder.BIG_ENDIAN)
            if ((bb.short.toInt() and 0xFFFF) != UDP_MAGIC) return null
            val streamId = bb.get().toInt() and 0xFF
            val flags = bb.get().toInt() and 0xFF
            val seq = bb.int
            val pts = bb.long
            if (streamId > 0x0F || (flags and FLAG_ENCRYPTED) == 0) return null
            val s = seq.toLong() and 0xFFFFFFFFL
            if (!replayOk(streamId, s)) return null
            val plain = open(key, udpNonce(streamId, seq), pkt.copyOfRange(0, UDP_HEADER_LEN), pkt, UDP_HEADER_LEN, len - UDP_HEADER_LEN)
                ?: return null
            replayCommit(streamId, s)
            return UdpHeader(streamId, flags, seq, pts) to plain
        }

        private fun replayOk(i: Int, s: Long): Boolean {
            if (s == 0L) return false
            if (s > max[i]) return true
            val back = max[i] - s
            return back < 64 && ((bitmap[i] ushr back.toInt()) and 1L) == 0L
        }

        private fun replayCommit(i: Int, s: Long) {
            if (s > max[i]) {
                val shift = s - max[i]
                bitmap[i] = if (shift >= 64) 1L else (bitmap[i] shl shift.toInt()) or 1L
                max[i] = s
            } else {
                bitmap[i] = bitmap[i] or (1L shl (max[i] - s).toInt())
            }
        }
    }

    // -----------------------------------------------------------------------
    // Identity (wrapped by Android Keystore) & trusted PCs
    // -----------------------------------------------------------------------

    class Identity(val secret: ByteArray, val pubkey: ByteArray) {
        val pubkeyHex: String = bytesToHex(pubkey)
        val deviceId: String = deviceIdFromPub(pubkey)
        val fingerprint: String = fingerprint(pubkey)
    }

    data class TrustedPc(val deviceId: String, val name: String, val staticPubHex: String, val pairedAtMs: Long)

    private const val PREFS = "edgelink_vault_v3"
    private const val WRAP_ALIAS = "edgelink_identity_wrap_v3"

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun wrapKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(WRAP_ALIAS, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(WRAP_ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
        )
        return gen.generateKey()
    }

    @Synchronized
    fun loadOrCreateIdentity(ctx: Context): Identity {
        val p = prefs(ctx)
        // Drop v2 material (predictable keys, shared-key trust) from older versions.
        ctx.getSharedPreferences("edgelink_vault", Context.MODE_PRIVATE).edit().clear().apply()

        p.getString("identity_wrapped", null)?.let { stored ->
            try {
                val blob = Base64.decode(stored, Base64.NO_WRAP)
                val c = Cipher.getInstance("AES/GCM/NoPadding")
                c.init(Cipher.DECRYPT_MODE, wrapKey(), GCMParameterSpec(128, blob, 0, 12))
                val secret = c.doFinal(blob, 12, blob.size - 12)
                if (secret.size == 32) return Identity(secret, x25519Public(secret))
            } catch (_: Exception) {
                // Keystore key lost (e.g. restored to a new device): fall through and re-pair.
            }
        }
        val secret = randomBytes(32)
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, wrapKey())
        val blob = c.iv + c.doFinal(secret)
        p.edit()
            .putString("identity_wrapped", Base64.encodeToString(blob, Base64.NO_WRAP))
            .remove("trusted_pcs")
            .apply()
        return Identity(secret, x25519Public(secret))
    }

    @Synchronized
    fun trustedPcs(ctx: Context): List<TrustedPc> {
        val arr = try { JSONArray(prefs(ctx).getString("trusted_pcs", "[]")) } catch (_: Exception) { JSONArray() }
        return (0 until arr.length()).mapNotNull { i ->
            val o = arr.optJSONObject(i) ?: return@mapNotNull null
            TrustedPc(o.optString("device_id"), o.optString("name"), o.optString("static_pub"), o.optLong("paired_at"))
        }
    }

    fun isTrusted(ctx: Context, pcStaticPub: ByteArray): Boolean {
        val hex = bytesToHex(pcStaticPub)
        return trustedPcs(ctx).any { it.staticPubHex == hex }
    }

    @Synchronized
    fun addTrusted(ctx: Context, name: String, pcStaticPub: ByteArray) {
        val id = deviceIdFromPub(pcStaticPub)
        val list = trustedPcs(ctx).filter { it.deviceId != id } +
            TrustedPc(id, name.take(64), bytesToHex(pcStaticPub), System.currentTimeMillis())
        saveTrusted(ctx, list)
    }

    @Synchronized
    fun forgetTrusted(ctx: Context, deviceId: String) {
        saveTrusted(ctx, trustedPcs(ctx).filter { it.deviceId != deviceId })
    }

    private fun saveTrusted(ctx: Context, list: List<TrustedPc>) {
        val arr = JSONArray()
        list.forEach {
            arr.put(JSONObject().put("device_id", it.deviceId).put("name", it.name)
                .put("static_pub", it.staticPubHex).put("paired_at", it.pairedAtMs))
        }
        prefs(ctx).edit().putString("trusted_pcs", arr.toString()).apply()
    }

    @Suppress("unused")
    private fun eof(): Nothing = throw EOFException()
}
