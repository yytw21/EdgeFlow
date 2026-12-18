package com.edgeflow.app.pairing

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ScanTicketTest {
    /** Same vector as `known_vector` in crates/edgeflow-protocol/src/scan_pair.rs. */
    @Test
    fun parsesRustVector() {
        val t = ScanTicket.parse("EFP1;K:AAECAwQFBgcICQoLDA0ODw;T:8PHy8_T19vf4-fr7_P3-_w;S:EdgeFlow\\;5G;P:a\\:b;;")!!
        assertArrayEquals(ByteArray(16) { it.toByte() }, t.keyHash)
        assertArrayEquals(ByteArray(16) { (0xF0 or it).toByte() }, t.token)
        assertEquals("EdgeFlow;5G", t.ssid)
        assertEquals("a:b", t.passphrase)
        assertEquals("scan:f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff", t.scanPurpose())
        assertArrayEquals(byteArrayOf(0x66, 0x68, 0x7a, 0xad.toByte()), ScanTicket.keyHash(ByteArray(32)).copyOf(4))
    }

    @Test
    fun withoutHotspotAndGarbage() {
        val t = ScanTicket.parse("EFP1;K:AAECAwQFBgcICQoLDA0ODw;T:8PHy8_T19vf4-fr7_P3-_w;;")!!
        assertNull(t.ssid)
        assertTrue(t.matches(ByteArray(32)).not())
        assertNull(ScanTicket.parse("WIFI:T:WPA;S:x;P:y;;"))
        assertNull(ScanTicket.parse("EFP1;K:abc;T:def;;"))
        assertNull(ScanTicket.parse("EFP1;T:8PHy8_T19vf4-fr7_P3-_w;;"))
    }
}
