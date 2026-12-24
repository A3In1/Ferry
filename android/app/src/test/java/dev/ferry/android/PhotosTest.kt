package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PhotosTest {
    @Test
    fun onlyAllowedComputersWithAccessSeePhotos() {
        assertNull(Photos.refusal(peerAllowed = true, access = true))
        assertEquals(Photos.NOT_ALLOWED, Photos.refusal(peerAllowed = false, access = true))
        assertEquals(Photos.NO_ACCESS, Photos.refusal(peerAllowed = true, access = false))
    }

    @Test
    fun photoIdsAreDigitsOnly() {
        assertEquals(42L, Photos.parseId("42"))
        assertNull(Photos.parseId(""))
        assertNull(Photos.parseId("42 OR 1=1"))
        assertNull(Photos.parseId("-1"))
        assertNull(Photos.parseId("9".repeat(30)))
    }

    @Test
    fun scansAreDecodedSmallEnough() {
        assertEquals(1, Photos.sampleSize(2000, 1500, 2200))
        assertEquals(2, Photos.sampleSize(4000, 3000, 2200))
        assertEquals(8, Photos.sampleSize(3000, 9000, 2200))
    }
}
