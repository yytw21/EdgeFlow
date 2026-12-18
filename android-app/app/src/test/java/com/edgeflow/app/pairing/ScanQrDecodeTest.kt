package com.edgeflow.app.pairing

import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.HybridBinarizer
import org.junit.Assert.assertEquals
import org.junit.Test

/** The PC's built-in QR encoder (crates/edgeflow-desktop/src/qr.rs) must be readable by zxing. */
class ScanQrDecodeTest {
    @Test
    fun zxingDecodesPcQrCode() {
        val lines = javaClass.classLoader!!.getResourceAsStream("scan_pair_qr.txt")!!
            .bufferedReader(Charsets.UTF_8).readLines().filter { it.isNotEmpty() }
        val expected = lines[0]
        val rows = lines.drop(1)
        val n = rows.size
        val cell = 8
        val quiet = 4
        val size = (n + 2 * quiet) * cell
        val px = IntArray(size * size) { 0xFFFFFFFF.toInt() }
        for (y in 0 until n) for (x in 0 until n) {
            if (rows[y][x] == '1') {
                for (dy in 0 until cell) for (dx in 0 until cell) {
                    px[((y + quiet) * cell + dy) * size + (x + quiet) * cell + dx] = 0xFF000000.toInt()
                }
            }
        }
        val result = MultiFormatReader().decode(
            BinaryBitmap(HybridBinarizer(RGBLuminanceSource(size, size, px))),
            mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE), DecodeHintType.PURE_BARCODE to true)
        )
        assertEquals(expected, result.text)
        val t = ScanTicket.parse(result.text)!!
        assertEquals("DESKTOP-SU5G6QF 4821", t.ssid)
        assertEquals("7r#Kq9;x", t.passphrase)
    }
}
