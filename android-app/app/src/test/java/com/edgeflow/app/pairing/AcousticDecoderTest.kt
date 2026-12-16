package com.edgeflow.app.pairing

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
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
