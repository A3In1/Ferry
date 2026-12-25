package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PhoneRemoteTest {
    @Test
    fun mediaCodesMatchTheCoreKeymap() {
        // core/src/keymap.rs: MUTE, VOLUME_UP, VOLUME_DOWN, MEDIA_PLAY_PAUSE, MEDIA_NEXT, MEDIA_PREVIOUS
        assertEquals(listOf(0x7F, 0x80, 0x81, 0xF0, 0xF1, 0xF2),
            listOf(PhoneRemote.MUTE, PhoneRemote.VOLUME_UP, PhoneRemote.VOLUME_DOWN, PhoneRemote.PLAY_PAUSE, PhoneRemote.NEXT, PhoneRemote.PREVIOUS))
    }

    @Test
    fun clicksMatchTheCoreButtons() {
        // core/src/fsp2.rs: BUTTON_LEFT, BUTTON_RIGHT, BUTTON_MIDDLE; a computer ignores 0
        assertEquals(listOf(1, 2, 3), listOf(PhoneRemote.LEFT_CLICK, PhoneRemote.RIGHT_CLICK, PhoneRemote.MIDDLE_CLICK))
    }

    @Test
    fun threeFingerSwipesGoWhereAMacTrackpadGoes() {
        assertNull(PhoneRemote.swipeKey(20f, -30f, 100f))
        assertEquals(PhoneRemote.RIGHT, PhoneRemote.swipeKey(-150f, 40f, 100f)) // the desktop on the right
        assertEquals(PhoneRemote.LEFT, PhoneRemote.swipeKey(150f, 40f, 100f))
        assertEquals(PhoneRemote.UP, PhoneRemote.swipeKey(40f, -150f, 100f))
        assertEquals(PhoneRemote.DOWN, PhoneRemote.swipeKey(40f, 150f, 100f))
    }

    @Test
    fun touchpadAccelerates() {
        assertEquals(0f, PhoneRemote.accel(0f))
        assertTrue(PhoneRemote.accel(30f) / 30f > PhoneRemote.accel(2f) / 2f)
        assertEquals(-PhoneRemote.accel(5f), PhoneRemote.accel(-5f), 0.0001f)
    }
}
