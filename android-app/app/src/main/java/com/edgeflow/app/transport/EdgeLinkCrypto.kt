package com.edgeflow.app.transport

import android.content.Context
import android.provider.Settings
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.EOFException
import java.math.BigInteger
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.SecureRandom

/**
 * Pure-Kotlin RFC 8439 ChaCha20 + RFC 7748 X25519 + EdgeLink v2 SAS & Encrypted TCP Framing.
 * Wire-compatible 1:1 with `crates/edgeflow-protocol/src/edgelink.rs`.
 */
object EdgeLinkCrypto {

    private val P = BigInteger.ONE.shiftLeft(255).subtract(BigInteger.valueOf(19))
    private val A24 = BigInteger.valueOf(121665)

    fun bytesToHex(bytes: ByteArray): String {
        val hex = "0123456789abcdef"
        val sb = StringBuilder(bytes.size * 2)
        for (b in bytes) {
            val v = b.toInt() and 0xFF
            sb.append(hex[v ushr 4])
            sb.append(hex[v and 0x0F])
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

    // -----------------------------------------------------------------------
    // RFC 8439 ChaCha20
    // -----------------------------------------------------------------------

    private fun rotl32(v: Int, c: Int): Int = (v shl c) or (v ushr (32 - c))

    private fun quarterRound(s: IntArray, a: Int, b: Int, c: Int, d: Int) {
        s[a] += s[b]; s[d] = rotl32(s[d] xor s[a], 16)
        s[c] += s[d]; s[b] = rotl32(s[b] xor s[c], 12)
        s[a] += s[b]; s[d] = rotl32(s[d] xor s[a], 8)
        s[c] += s[d]; s[b] = rotl32(s[b] xor s[c], 7)
    }

    private fun le32(b: ByteArray, off: Int): Int =
        (b[off].toInt() and 0xFF) or
            ((b[off + 1].toInt() and 0xFF) shl 8) or
            ((b[off + 2].toInt() and 0xFF) shl 16) or
            ((b[off + 3].toInt() and 0xFF) shl 24)

    private fun chacha20Block(key: ByteArray, counter: Int, nonce: ByteArray): ByteArray {
        val state = IntArray(16)
        state[0] = 0x61707865
        state[1] = 0x3320646e
        state[2] = 0x79622d32
        state[3] = 0x6b206574
        for (i in 0 until 8) state[4 + i] = le32(key, i * 4)
        state[12] = counter
        for (i in 0 until 3) state[13 + i] = le32(nonce, i * 4)

        val w = state.copyOf()
        repeat(10) {
            quarterRound(w, 0, 4, 8, 12)
            quarterRound(w, 1, 5, 9, 13)
            quarterRound(w, 2, 6, 10, 14)
            quarterRound(w, 3, 7, 11, 15)

            quarterRound(w, 0, 5, 10, 15)
            quarterRound(w, 1, 6, 11, 12)
            quarterRound(w, 2, 7, 8, 13)
            quarterRound(w, 3, 4, 9, 14)
        }
        val out = ByteArray(64)
        for (i in 0 until 16) {
            val v = w[i] + state[i]
            out[i * 4] = (v and 0xFF).toByte()
            out[i * 4 + 1] = ((v ushr 8) and 0xFF).toByte()
            out[i * 4 + 2] = ((v ushr 16) and 0xFF).toByte()
            out[i * 4 + 3] = ((v ushr 24) and 0xFF).toByte()
        }
        return out
    }

    fun chacha20Xor(key: ByteArray, nonce: ByteArray, initialCounter: Int, data: ByteArray) {
        var counter = initialCounter
        var offset = 0
        while (offset < data.size) {
            val ks = chacha20Block(key, counter, nonce)
            val n = minOf(64, data.size - offset)
            for (i in 0 until n) {
                data[offset + i] = (data[offset + i].toInt() xor ks[i].toInt()).toByte()
            }
            offset += n
            counter++
        }
    }

    // -----------------------------------------------------------------------
    // RFC 7748 X25519
    // -----------------------------------------------------------------------

    private fun decodeLittleEndian256(b: ByteArray, maskTopBit: Boolean): BigInteger {
        val rev = ByteArray(32)
        for (i in 0 until 32) rev[i] = b[31 - i]
        if (maskTopBit) rev[0] = (rev[0].toInt() and 0x7F).toByte()
        return BigInteger(1, rev)
    }

    private fun encodeLittleEndian256(v: BigInteger): ByteArray {
        val modded = v.mod(P)
        val raw = modded.toByteArray()
        val out = ByteArray(32)
        var dst = 0
        for (i in raw.size - 1 downTo 0) {
            if (dst < 32) {
                out[dst++] = raw[i]
            }
        }
        return out
    }

    fun x25519(scalar: ByteArray, uCoord: ByteArray): ByteArray {
        val kBytes = scalar.copyOf(32)
        kBytes[0] = (kBytes[0].toInt() and 248).toByte()
        kBytes[31] = (kBytes[31].toInt() and 127).toByte()
        kBytes[31] = (kBytes[31].toInt() or 64).toByte()

        val x1 = decodeLittleEndian256(uCoord, maskTopBit = true)
        var x2 = BigInteger.ONE
        var z2 = BigInteger.ZERO
        var x3 = x1
        var z3 = BigInteger.ONE
        var swap = 0

        for (t in 254 downTo 0) {
            val kt = (kBytes[t ushr 3].toInt() ushr (t and 7)) and 1
            swap = swap xor kt
            if (swap != 0) {
                val tx = x2; x2 = x3; x3 = tx
                val tz = z2; z2 = z3; z3 = tz
            }
            swap = kt

            val a = x2.add(z2).mod(P)
            val aa = a.multiply(a).mod(P)
            val b = x2.subtract(z2).mod(P)
            val bb = b.multiply(b).mod(P)
            val e = aa.subtract(bb).mod(P)
            val c = x3.add(z3).mod(P)
            val d = x3.subtract(z3).mod(P)
            val da = d.multiply(a).mod(P)
            val cb = c.multiply(b).mod(P)
            x3 = da.add(cb).mod(P).let { it.multiply(it).mod(P) }
            z3 = x1.multiply(da.subtract(cb).mod(P).let { it.multiply(it).mod(P) }).mod(P)
            x2 = aa.multiply(bb).mod(P)
            z2 = e.multiply(aa.add(A24.multiply(e)).mod(P)).mod(P)
        }
        if (swap != 0) {
            val tx = x2; x2 = x3; x3 = tx
            val tz = z2; z2 = z3; z3 = tz
        }
        val invZ2 = z2.modPow(P.subtract(BigInteger.valueOf(2)), P)
        return encodeLittleEndian256(x2.multiply(invZ2).mod(P))
    }

    fun x25519Public(secret: ByteArray): ByteArray {
        val base = ByteArray(32)
        base[0] = 9
        return x25519(secret, base)
    }

    private fun compareLex(a: ByteArray, b: ByteArray): Int {
        for (i in 0 until 32) {
            val ai = a[i].toInt() and 0xFF
            val bi = b[i].toInt() and 0xFF
            if (ai != bi) return ai - bi
        }
        return 0
    }

    fun deriveSessionAndSas(sharedSecret: ByteArray, pubA: ByteArray, pubB: ByteArray): Pair<ByteArray, String> {
        val (lo, hi) = if (compareLex(pubA, pubB) <= 0) pubA to pubB else pubB to pubA
        val keyBuf = ByteArray(64)
        for (i in 0 until 32) {
            keyBuf[i] = (lo[i].toInt() xor sharedSecret[i].toInt()).toByte()
            keyBuf[32 + i] = (hi[i].toInt() xor sharedSecret[i].toInt()).toByte()
        }
        chacha20Xor(sharedSecret, "EdgeLinkV2Ky".toByteArray(Charsets.US_ASCII), 1, keyBuf)
        val sessionKey = keyBuf.copyOfRange(0, 32)

        val sasBuf = ByteArray(16)
        System.arraycopy(lo, 0, sasBuf, 0, 8)
        System.arraycopy(hi, 0, sasBuf, 8, 8)
        chacha20Xor(sessionKey, "EdgeLinkSAS6".toByteArray(Charsets.US_ASCII), 1, sasBuf)
        val rawNum = ((sasBuf[0].toLong() and 0xFF) shl 24) or
            ((sasBuf[1].toLong() and 0xFF) shl 16) or
            ((sasBuf[2].toLong() and 0xFF) shl 8) or
            (sasBuf[3].toLong() and 0xFF)
        val sas = String.format("%06d", rawNum % 1_000_000L)
        return sessionKey to sas
    }

    // -----------------------------------------------------------------------
    // Encrypted TCP Framing
    // -----------------------------------------------------------------------

    fun makeNonce(directionTag: Int, counter: Long): ByteArray {
        val bb = ByteBuffer.allocate(12).order(ByteOrder.BIG_ENDIAN)
        bb.putInt(directionTag)
        bb.putLong(counter)
        return bb.array()
    }

    fun writeEncryptedTcpFrame(
        out: DataOutputStream,
        key: ByteArray,
        directionTag: Int,
        counter: Long,
        msgType: Int,
        payload: ByteArray
    ) {
        val plain = ByteArray(1 + payload.size)
        plain[0] = msgType.toByte()
        if (payload.isNotEmpty()) System.arraycopy(payload, 0, plain, 1, payload.size)
        chacha20Xor(key, makeNonce(directionTag, counter), 1, plain)

        val totalLen = 1 + 8 + plain.size
        out.writeInt(totalLen)
        out.writeByte(0xFF)
        out.writeLong(counter)
        out.write(plain)
        out.flush()
    }

    fun readEncryptedTcpFrame(
        inp: DataInputStream,
        key: ByteArray,
        directionTag: Int
    ): Pair<Int, ByteArray> {
        val totalLen = inp.readInt()
        if (totalLen < 1 || totalLen > 16 * 1024 * 1024) {
            throw EOFException("Invalid frame length: $totalLen")
        }
        val marker = inp.readUnsignedByte()
        if (marker != 0xFF) {
            val payload = ByteArray(totalLen - 1)
            if (payload.isNotEmpty()) inp.readFully(payload)
            return marker to payload
        }
        val counter = inp.readLong()
        val cipher = ByteArray(totalLen - 9)
        inp.readFully(cipher)
        chacha20Xor(key, makeNonce(directionTag, counter), 1, cipher)
        val msgType = cipher[0].toInt() and 0xFF
        val payload = cipher.copyOfRange(1, cipher.size)
        return msgType to payload
    }

    // -----------------------------------------------------------------------
    // Persistent Identity & Trusted Peers Store
    // -----------------------------------------------------------------------

    data class Identity(
        val deviceId: String,
        val secret: ByteArray,
        val pubkey: ByteArray,
        val pubkeyHex: String
    )

    fun loadOrCreateIdentity(context: Context): Identity {
        val prefs = context.getSharedPreferences("edgelink_vault", Context.MODE_PRIVATE)
        var devId = prefs.getString("device_id", null)
        if (devId.isNullOrBlank()) {
            val aid = Settings.Secure.getString(context.contentResolver, Settings.Secure.ANDROID_ID) ?: ""
            devId = if (aid.length >= 16) aid.substring(0, 16).lowercase()
            else {
                val rnd = ByteArray(8)
                SecureRandom().nextBytes(rnd)
                bytesToHex(rnd)
            }
            prefs.edit().putString("device_id", devId).apply()
        }
        var secHex = prefs.getString("local_secret_hex", null)
        var sec = secHex?.let { hexToBytes(it) }?.takeIf { it.size == 32 }
        if (sec == null) {
            sec = ByteArray(32)
            SecureRandom().nextBytes(sec)
            secHex = bytesToHex(sec)
            prefs.edit().putString("local_secret_hex", secHex).apply()
        }
        val pub = x25519Public(sec)
        return Identity(devId, sec, pub, bytesToHex(pub))
    }

    fun getTrustedKey(context: Context, pcId: String): ByteArray? {
        val prefs = context.getSharedPreferences("edgelink_vault", Context.MODE_PRIVATE)
        val hex = prefs.getString("peer_key_$pcId", null) ?: return null
        return hexToBytes(hex)?.takeIf { it.size == 32 }
    }

    fun saveTrustedKey(context: Context, pcId: String, key: ByteArray) {
        val prefs = context.getSharedPreferences("edgelink_vault", Context.MODE_PRIVATE)
        prefs.edit().putString("peer_key_$pcId", bytesToHex(key)).apply()
    }
}
