package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

class Phase11Test {
    @Test
    fun cameraIsOffAndNeedsThePermission() {
        assertFalse(Grant.CAMERA in Grants.read { _, d -> d })
        assertEquals(listOf(android.Manifest.permission.CAMERA), Grant.CAMERA.permissions)
    }

    @Test
    fun picksTheNearestEncodableSize() {
        val sizes = listOf(4000 to 3000, 1920 to 1080, 1280 to 720, 1440 to 1080, 640 to 480, 1000 to 750)
        assertEquals(1280 to 720, PhoneCamera.pickSize(sizes, 1280, 720))
        assertEquals(1920 to 1080, PhoneCamera.pickSize(sizes, 1920, 1080))
        // a 4:3 ask gets 4:3; widths the encoder dislikes (not a multiple of 16, like 1000) are skipped
        assertEquals(1440 to 1080, PhoneCamera.pickSize(sizes, 1400, 1050))
        assertEquals(640 to 480, PhoneCamera.pickSize(sizes, 960, 720))
        assertNull(PhoneCamera.pickSize(emptyList(), 1280, 720))
    }

    @Test
    fun letsTheExposureGetLongerInTheDark() {
        // a vivo V2222's ranges
        val ranges = listOf(10 to 10, 15 to 15, 15 to 24, 24 to 24, 2 to 30, 30 to 30)
        assertEquals(2 to 30, PhoneCamera.pickFps(ranges, 30))
        assertEquals(15 to 24, PhoneCamera.pickFps(ranges, 24))
        // faster than the camera goes: its fastest, never a range it doesn't have
        assertEquals(30, PhoneCamera.pickFps(ranges, 60)?.second)
        assertNull(PhoneCamera.pickFps(emptyList(), 30))
    }
}
