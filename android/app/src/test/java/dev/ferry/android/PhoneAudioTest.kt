package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class PhoneAudioTest {
    @Test
    fun soundIsOffAndNeedsTheMicrophonePermission() {
        assertFalse(Grant.SOUND in Grants.read { _, d -> d })
        assertEquals(listOf(android.Manifest.permission.RECORD_AUDIO), Grant.SOUND.permissions)
    }

    @Test
    fun tenMillisecondChunks() {
        assertEquals(1920, PhoneAudio.chunkBytes(48000, 2))
        assertEquals(882, PhoneAudio.chunkBytes(44100, 1))
    }
}
