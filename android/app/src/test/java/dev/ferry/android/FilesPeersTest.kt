package dev.ferry.android

import dev.ferry.core.FfiEvent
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
        val files = Grant.FILES.key
        PeerGrants.replace(files, listOf("mac", "pc"))
        assertTrue(PeerGrants.has(files, "mac") && PeerGrants.has(files, "pc"))
        PeerGrants.set(files, "pc", false)
        assertFalse(PeerGrants.has(files, "pc"))
        assertFalse(PeerGrants.has(files, "later")) // paired after Files was turned on
        PeerGrants.set(files, "later", true)
        assertEquals(setOf("mac", "later"), PeerGrants.peers(files))
        PeerGrants.replace(Grant.CLIPBOARD.key, listOf("mac"))
        PeerGrants.forget("mac") // forgetting drops it under every feature
        assertEquals(setOf("later"), PeerGrants.peers(files))
        assertTrue(PeerGrants.peers(Grant.CLIPBOARD.key).isEmpty())
        PeerGrants.replace(files, emptyList())
        assertTrue(PeerGrants.peers(files).isEmpty())
    }

    @Test
    fun aComputerPairedLaterGetsNothing() {
        PeerGrants.replace(Grant.NOTIFICATIONS.key, listOf("mac"))
        // the switch is off in this test (Grants.on is empty), so nobody gets it
        assertFalse(Grants.forPeer("mac", Grant.NOTIFICATIONS))
        Grants.on.value = setOf(Grant.NOTIFICATIONS)
        try {
            assertTrue(Grants.forPeer("mac", Grant.NOTIFICATIONS))
            assertFalse(Grants.forPeer("new pc", Grant.NOTIFICATIONS))
            val n = FfiEvent.NotificationRemoved("k")
            assertTrue(Grants.mayGet("mac", n))
            assertFalse(Grants.mayGet("new pc", n))
            assertTrue(Grants.mayGet("new pc", FfiEvent.Ring(true))) // not a phone-to-computer feature
        } finally {
            Grants.on.value = emptySet()
            PeerGrants.replace(Grant.NOTIFICATIONS.key, emptyList())
        }
    }

    @Test
    fun eventsBelongToTheirFeature() {
        assertEquals(Grant.NOTIFICATIONS, Grants.of(FfiEvent.NotificationRemoved("k")))
        assertEquals(Grant.MESSAGES, Grants.of(FfiEvent.Code("123456", "Bank", 0, 60u)))
        assertEquals(Grant.LINKS, Grants.of(FfiEvent.Link("https://example.com")))
        assertEquals(Grant.DND, Grants.of(FfiEvent.Dnd(true)))
        assertNull(Grants.of(FfiEvent.Ring(true)))
    }

    @Test
    fun computersPairedBeforeTheUpgradeKeepWhatTheyHad() {
        val kept = PeerGrants.upgrade(setOf(Grant.MESSAGES, Grant.FILES), listOf("mac", "pc"))
        assertEquals(setOf("mac", "pc"), kept[Grant.MESSAGES.key])
        assertEquals(setOf("mac", "pc"), kept[PeerGrants.CONTROL])
        assertNull(kept[Grant.FILES.key]) // Files already had its own list
        assertNull(kept[Grant.CALLS.key]) // off: nobody
    }
}
