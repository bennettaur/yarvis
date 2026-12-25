package dev.yarvis.android.ui.voice

import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RecordingTest {
    @Test
    fun `it wraps every sample in a 16 kHz mono WAV`() {
        val recording = Recording()
        repeat(50) { recording.append(sound()) }
        val wav = ByteBuffer.wrap(recording.finish()!!).order(ByteOrder.LITTLE_ENDIAN)

        val samples = 50 * SPEECH_SAMPLE_RATE / 10
        assertEquals(44 + samples * 2, wav.capacity())
        assertEquals("RIFF", String(wav.array(), 0, 4))
        assertEquals("WAVEfmt ", String(wav.array(), 8, 8))
        assertEquals(36 + samples * 2, wav.getInt(4))
        assertEquals(1, wav.getShort(22).toInt())
        assertEquals(16_000, wav.getInt(24))
        assertEquals(32_000, wav.getInt(28))
        assertEquals(samples * 2, wav.getInt(40))
        assertEquals(sound()[1], wav.getShort(46))
    }

    @Test
    fun `one short word in a long silence is kept, and pure silence isn't`() {
        val recording = Recording()
        repeat(20) { recording.append(ShortArray(1600)) }
        assertNull(recording.finish())
        recording.append(sound(samples = 800))
        assertNotNull(recording.finish())
        assertNull(Recording().finish())
    }

    @Test
    fun `it stops growing at the cap`() {
        val recording = Recording(maxSamples = 1000)
        recording.append(sound())
        assertTrue(recording.full)
        assertEquals(44 + 2000, recording.finish()!!.size)
    }
}
