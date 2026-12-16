package com.edgeflow.app.transport

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException

/**
 * Same vectors as `cross_language_vectors` in crates/edgeflow-protocol/src/secure.rs: if both
 * test suites pass, the Kotlin and Rust implementations agree byte for byte.
 */
class EdgeLinkCryptoTest {

    private fun hex(s: String) = EdgeLinkCrypto.hexToBytes(s)!!
    private fun h(b: ByteArray) = EdgeLinkCrypto.bytesToHex(b)

    @Test
    fun x25519MatchesRfc7748() {
        val alice = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
        val bob = hex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
        assertEquals("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a", h(EdgeLinkCrypto.x25519Public(alice)))
        assertEquals(
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
            h(EdgeLinkCrypto.x25519(alice, EdgeLinkCrypto.x25519Public(bob))!!)
        )
        assertNull("low-order point must be rejected", EdgeLinkCrypto.x25519(alice, ByteArray(32)))
    }

    @Test
    fun crossLanguageVectors() {
        val th = EdgeLinkCrypto.transcriptHash(
            "pc-hello".toByteArray(), "phone-hello".toByteArray(), "reveal".toByteArray()
        )
        assertEquals("ba9b96acd24ad925006546040866715b71e09754a87e7be56a35f76c0ac7f370", h(th))
        val s = EdgeLinkCrypto.deriveSession(ByteArray(32) { 0x11 }, ByteArray(32) { 0x22 }, th)
        assertEquals("f0d64e70c713d07d34847d84772ae3344247d094b1a28757c316d1a31795016d", h(s.tcpPcToPhone))
        assertEquals("363071", s.codePc)
        assertEquals("152574", s.codePhone)
        assertEquals(
            "39b3271b41cfdfee28e0d038bda2db33782e9684739c7866a91b2bfbea2c073b",
            h(EdgeLinkCrypto.confirmMac(s.confirmPc, th, "paired"))
        )
        assertEquals(
            "fccdc340fd473435b808ba1d84c810eda0517df4f26fbeb80eb3cf27fe48364e",
            h(EdgeLinkCrypto.commitment(ByteArray(32) { 0x33 }, ByteArray(16) { 0x44 }))
        )
        val buf = ByteArrayOutputStream()
        EdgeLinkCrypto.TcpSealer(s.tcpPcToPhone, EdgeLinkCrypto.DIR_PC_TO_PHONE)
            .writeFrame(DataOutputStream(buf), 0x51, "hello".toByteArray())
        assertEquals(
            "0000001e0000000000000000d2a010e1c66ad120e3de372a596ecc11100b0d0b7e36",
            h(buf.toByteArray())
        )
    }

    @Test
    fun tcpFramesRejectTamperReplayAndWrongDirection() {
        val key = ByteArray(32) { it.toByte() }
        val buf = ByteArrayOutputStream()
        val sealer = EdgeLinkCrypto.TcpSealer(key, EdgeLinkCrypto.DIR_PHONE_TO_PC)
        sealer.writeFrame(DataOutputStream(buf), 0x52, byteArrayOf(1, 2, 3))
        val frame = buf.toByteArray()

        val ok = EdgeLinkCrypto.TcpOpener(key, EdgeLinkCrypto.DIR_PHONE_TO_PC)
            .readFrame(DataInputStream(ByteArrayInputStream(frame)))
        assertEquals(0x52, ok.first)
        assertArrayEquals(byteArrayOf(1, 2, 3), ok.second)

        fun rejects(bytes: ByteArray, dir: Int = EdgeLinkCrypto.DIR_PHONE_TO_PC, twice: Boolean = false) {
            val opener = EdgeLinkCrypto.TcpOpener(key, dir)
            val inp = DataInputStream(ByteArrayInputStream(if (twice) bytes + bytes else bytes))
            try {
                opener.readFrame(inp)
                if (twice) opener.readFrame(inp)
                fail("frame must be rejected")
            } catch (_: IOException) {
            }
        }
        rejects(frame.copyOf().also { it[it.size - 1] = (it[it.size - 1].toInt() xor 1).toByte() })
        rejects(frame, dir = EdgeLinkCrypto.DIR_PC_TO_PHONE)
        rejects(frame, twice = true) // replay of counter 0
    }

    @Test
    fun udpRejectsReplayAndForgery() {
        val key = ByteArray(32) { 7 }
        val sealer = EdgeLinkCrypto.UdpSealer(key)
        val opener = EdgeLinkCrypto.UdpOpener(key)
        val p1 = sealer.seal(0x04, 0, 1234, byteArrayOf(9, 9))!!
        val p2 = sealer.seal(0x04, 0, 1235, byteArrayOf(8))!!
        assertNotNull(opener.open(p2, p2.size))
        val r1 = opener.open(p1, p1.size) // late but inside the window
        assertNotNull(r1)
        assertEquals(1234L, r1!!.first.ptsUs)
        assertNull("replay", opener.open(p1, p1.size))
        val forged = p2.copyOf().also { it[17] = (it[17].toInt() xor 0x40).toByte() }
        assertNull("forgery", EdgeLinkCrypto.UdpOpener(key).open(forged, forged.size))
        val plain = p2.copyOf().also { it[3] = 0 } // clears FLAG_ENCRYPTED
        assertNull("plaintext", EdgeLinkCrypto.UdpOpener(key).open(plain, plain.size))
    }

    @Test
    fun codeComparisonIgnoresSpacesOnly() {
        assertTrue(EdgeLinkCrypto.codeMatches("123456", "123 456"))
        assertFalse(EdgeLinkCrypto.codeMatches("123456", "123457"))
        assertFalse(EdgeLinkCrypto.codeMatches("123456", "12345"))
    }

    @Test
    fun deviceIdIsBoundToPublicKey() {
        val pub = EdgeLinkCrypto.x25519Public(ByteArray(32) { 5 })
        assertEquals(16, EdgeLinkCrypto.deviceIdFromPub(pub).length)
        assertTrue(EdgeLinkCrypto.fingerprint(pub).matches(Regex("[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{4}")))
    }
}
