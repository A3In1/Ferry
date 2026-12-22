package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class FilesPeersTest {
    @Test
    fun onlyAllowedComputersMayBrowse() {
        assertNull(PhoneFiles.refusal(null, filesOn = true, peerAllowed = true, access = true))
        assertEquals(
            "Allow this computer under Files in Ferry on the phone",
            PhoneFiles.refusal(null, filesOn = true, peerAllowed = false, access = true),
        )
        assertEquals("Turn on Files in Ferry on the phone", PhoneFiles.refusal(null, filesOn = false, peerAllowed = true, access = true))
        assertEquals("Allow All files access for Ferry on the phone", PhoneFiles.refusal(null, filesOn = true, peerAllowed = true, access = false))
        assertEquals("old phone", PhoneFiles.refusal("old phone", filesOn = true, peerAllowed = true, access = true))
    }

    @Test
    fun perComputerSwitches() {
        FilesPeers.replace(listOf("mac", "pc"))
        assertTrue("mac" in FilesPeers && "pc" in FilesPeers)
        FilesPeers.set("pc", false)
        assertFalse("pc" in FilesPeers)
        assertFalse("later" in FilesPeers) // paired after Files was turned on
        FilesPeers.set("later", true)
        assertEquals(setOf("mac", "later"), FilesPeers.allowed.value)
        FilesPeers.replace(emptyList())
        assertTrue(FilesPeers.allowed.value.isEmpty())
    }
}
