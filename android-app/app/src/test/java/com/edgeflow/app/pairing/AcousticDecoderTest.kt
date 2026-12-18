package com.edgeflow.app.pairing

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.random.Random

class AcousticDecoderTest {

    /** Produced by the Rust encoder through a simulated room (echo, noise, hum), 48 kHz PCM16. */
    @Test
    fun decodesFixtureFromRustEncoder() {
        val wav = javaClass.classLoader!!.getResourceAsStream("acoustic_363071.wav")!!.readBytes()
        val bb = ByteBuffer.wrap(wav).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(48_000, bb.getInt(24))
        val n = (wav.size - 44) / 2
        val pcm = ShortArray(n) { bb.getShort(44 + it * 2) }
        val dec = AcousticDecoder(48_000)
        var got: String? = null
        var off = 0
        while (off < n && got == null) {
            val len = minOf(2400, n - off)
            got = dec.push(pcm.copyOfRange(off, off + len), len)
            off += len
        }
        assertEquals("363071", got)
    }

    @Test
    fun ignoresNoise() {
        val rnd = Random(5)
        val noise = FloatArray(48_000 * 4) { rnd.nextFloat() - 0.5f }
        assertNull(AcousticDecoder(48_000).push(noise))
    }

    @Test
    fun toneMappingMatchesRust() {
        // Data tones of "907214" as produced by edgeflow_protocol::acoustic::code_to_tones.
        assertEquals("907214", AcousticDecoder.tonesToCode(listOf(11, 1, 9, 1, 3, 8, 7)))
        assertNull(AcousticDecoder.tonesToCode(listOf(11, 1, 9, 1, 3, 8, 6)))
    }
}

class AcousticEncoderTest {

    private fun readPcm(name: String): ShortArray {
        val wav = javaClass.classLoader!!.getResourceAsStream(name)!!.readBytes()
        val bb = ByteBuffer.wrap(wav).order(ByteOrder.LITTLE_ENDIAN)
        return ShortArray((wav.size - 44) / 2) { bb.getShort(44 + it * 2) }
    }

    /** The phone plays what the PC decodes: Kotlin must render the same samples as Rust. */
    @Test
    fun matchesRustEncoderSampleBySample() {
        val rust = readPcm("acoustic_phone_152574_clean.wav")
        val ours = AcousticEncoder.toPcm16(AcousticEncoder.encodeFrame("152574", 48_000, AcousticDecoder.BAND_PHONE_TO_PC)!!)
        assertEquals(rust.size, ours.size)
        var maxDiff = 0
        for (i in rust.indices) maxDiff = maxOf(maxDiff, kotlin.math.abs(rust[i] - ours[i]))
        assertTrue("max sample difference $maxDiff", maxDiff <= 2)
    }

    @Test
    fun phoneBandRoundTripAndBandsAreSeparate() {
        val frame = AcousticEncoder.encodeFrame("152574", 48_000, AcousticDecoder.BAND_PHONE_TO_PC)!!
        val twice = frame + frame
        assertEquals("152574", AcousticDecoder(48_000, AcousticDecoder.BAND_PHONE_TO_PC).push(twice))
        // The phone's own playback must never be decoded by the phone's PC-band listener.
        assertNull(AcousticDecoder(48_000, AcousticDecoder.BAND_PC_TO_PHONE).push(twice))
    }
}
