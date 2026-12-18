package com.edgeflow.app.pairing

import java.security.MessageDigest

/**
 * Scan-to-pair QR ticket, the Kotlin twin of `crates/edgeflow-protocol/src/scan_pair.rs`:
 *
 *     EFP1;K:<pc key hash>;T:<token>;S:<hotspot ssid>;P:<hotspot passphrase>;;
 *
 * K and T are unpadded base64url of 16 bytes; S/P are optional and escaped like `WIFI:` QR codes.
 * See the Rust file for the security argument.
 */
class ScanTicket(
    val keyHash: ByteArray,
    val token: ByteArray,
    val ssid: String?,
    val passphrase: String?,
) {
    /** True if [pcStatic] is the PC that showed this code. */
    fun matches(pcStatic: ByteArray): Boolean = MessageDigest.isEqual(keyHash(pcStatic), keyHash)

    /** Purpose string of the phone's PAIR_CONFIRM MAC in scan mode. */
    fun scanPurpose(): String = "scan:" + token.joinToString("") { "%02x".format(it.toInt() and 0xFF) }

    companion object {
        const val PREFIX = "EFP1;"

        fun keyHash(pcStatic: ByteArray): ByteArray =
            MessageDigest.getInstance("SHA-256").digest(pcStatic).copyOf(16)

        fun parse(text: String): ScanTicket? {
            val body = text.trim().removePrefix(PREFIX).takeIf { text.trim().startsWith(PREFIX) } ?: return null
            var k: ByteArray? = null
            var t: ByteArray? = null
            var s: String? = null
            var p: String? = null
            for (field in splitUnescaped(body)) {
                if (field.isEmpty()) continue
                val i = field.indexOf(':')
                if (i <= 0) return null
                val v = field.substring(i + 1)
                when (field.substring(0, i)) {
                    "K" -> k = b64url16(v) ?: return null
                    "T" -> t = b64url16(v) ?: return null
                    "S" -> s = unescape(v).takeIf { it.isNotEmpty() && it.toByteArray().size <= 32 }
                    "P" -> p = unescape(v).takeIf { it.length <= 63 }
                }
            }
            return ScanTicket(k ?: return null, t ?: return null, s, p)
        }

        private fun splitUnescaped(s: String): List<String> {
            val parts = ArrayList<String>()
            val cur = StringBuilder()
            var i = 0
            while (i < s.length) {
                val c = s[i]
                when {
                    c == '\\' && i + 1 < s.length -> { cur.append(c).append(s[i + 1]); i++ }
                    c == ';' -> { parts.add(cur.toString()); cur.setLength(0) }
                    else -> cur.append(c)
                }
                i++
            }
            if (cur.isNotEmpty()) parts.add(cur.toString())
            return parts
        }

        private fun unescape(s: String): String {
            val out = StringBuilder()
            var i = 0
            while (i < s.length) {
                if (s[i] == '\\' && i + 1 < s.length) i++
                out.append(s[i])
                i++
            }
            return out.toString()
        }

        private const val B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"

        private fun b64url16(s: String): ByteArray? {
            if (s.length != 22) return null
            var bits = 0
            var n = 0
            val out = java.io.ByteArrayOutputStream(16)
            for (c in s) {
                val v = B64.indexOf(c)
                if (v < 0) return null
                bits = (bits shl 6) or v
                n += 6
                if (n >= 8) {
                    n -= 8
                    out.write((bits shr n) and 0xFF)
                    bits = bits and ((1 shl n) - 1)
                }
            }
            if (bits != 0) return null
            return out.toByteArray().takeIf { it.size == 16 }
        }
    }
}
