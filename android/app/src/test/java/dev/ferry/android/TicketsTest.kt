package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TicketsTest {
    @Test
    fun extractsTickets() {
        val t = "ferry://pair?v=1&id=abc&s=00&n=Mac&a=192.168.1.2:4000"
        assertEquals(t, Tickets.extract(t))
        assertEquals(t, Tickets.extract("  $t\n"))
        assertNull(Tickets.extract(null))
        assertNull(Tickets.extract("ferry://pair?"))
        assertNull(Tickets.extract("https://example.com/?ferry://pair?v=1"))
        assertNull(Tickets.extract("ferry://other?v=1"))
    }

    /** S5: the name shown before pairing from a link; display only, never trusted. */
    @Test
    fun linkTargets() {
        assertEquals("Vara's MacBook Pro & co/ü", Tickets.target("ferry://pair?v=1&id=x&s=00&n=Vara%27s%20MacBook%20Pro%20%26%20co%2F%C3%BC&a="))
        assertEquals("Mac", Tickets.target("ferry://pair?v=1&id=x&n=M%0Aac"))
        assertNull(Tickets.target("ferry://pair?v=1&id=x"))
        assertNull(Tickets.target("ferry://pair?v=1&n=%G1"))
        assertNull(Tickets.target("ferry://pair?v=1&n=%F"))
        assertNull(Tickets.target("ferry://pair?v=1&n="))
    }

    @Test
    fun pickerAddresses() {
        val t = "ferry://pair?v=1&id=abc&s=00&n=Mac&a=192.168.1.2:4000"
        assertEquals("abc", Tickets.id(t))
        assertNull(Tickets.id("ferry://pair?v=1&s=00"))
        assertEquals(
            "ferry://pair?v=1&id=abc&s=00&n=Mac&a=10.0.0.5:47101,[fe80::1%3]:47101",
            Tickets.withAddrs(t, listOf("10.0.0.5:47101", "[fe80::1%3]:47101")),
        )
        assertEquals("ferry://pair?v=1&id=abc&a=1.2.3.4:5", Tickets.withAddrs("ferry://pair?v=1&id=abc", listOf("1.2.3.4:5")))
    }

    @Test
    fun typedCodes() {
        assertEquals("12345678", Tickets.code(" 1234 5678 "))
        assertEquals("12345678", Tickets.code("1234-5678"))
        assertNull(Tickets.code("1234567"))
        assertNull(Tickets.code("123456789"))
        assertNull(Tickets.code("1234567a"))
    }

    @Test
    fun friendlyErrors() {
        assertTrue(Errors.friendly("the other device rejected the ticket (expired, already used, or not current)").startsWith("That QR code has expired"))
        assertEquals("Pairing was declined on the other device.", Errors.friendly("reason=pairing declined on the other device"))
        assertTrue(Errors.friendly("reason=connect to the other device: timed out").startsWith("Couldn't reach your computer"))
        assertTrue(Errors.friendly("pairing attempt with an invalid, expired or used ticket").startsWith("That QR code has expired"))
        assertEquals("Disk exploded", Errors.friendly("reason=disk exploded"))
        assertEquals("Something went wrong. Try again.", Errors.friendly("reason="))
    }

    @Test
    fun wording() {
        assertEquals("1 file", count(1, "file"))
        assertEquals("3 files", count(3, "file"))
        assertEquals("", joinAnd(emptyList()))
        assertEquals("Wi-Fi", joinAnd(listOf("Wi-Fi")))
        assertEquals("Wi-Fi and USB", joinAnd(listOf("Wi-Fi", "USB")))
        assertEquals("Wi-Fi, USB and Bluetooth", joinAnd(listOf("Wi-Fi", "USB", "Bluetooth")))
    }

    @Test
    fun formatsHostPort() {
        assertEquals("192.168.1.2:4000", Tickets.hostPort("192.168.1.2", 0, 4000))
        assertEquals("[2001:db8::1]:4000", Tickets.hostPort("2001:db8::1", 0, 4000))
        assertEquals("[fe80::1%3]:4000", Tickets.hostPort("fe80::1%wlan0", 3, 4000))
    }

    @Test
    fun pairingLinksStayOnThisNetwork() {
        val own = listOf(java.net.InetAddress.getByName("192.168.1.20"), java.net.InetAddress.getByName("2001:db8:1:2::20"))
        assertTrue(Tickets.isLocal("192.168.1.5:4433", own))
        assertTrue(Tickets.isLocal("10.0.0.2:1", own))
        assertTrue(Tickets.isLocal("[fe80::1%3]:1", own))
        assertTrue(Tickets.isLocal("[fd12::1]:1", own))
        assertTrue(Tickets.isLocal("[2001:db8:1:2::9]:1", own)) // the phone's own /64
        assertFalse(Tickets.isLocal("[2001:db8:9:9::9]:1", own))
        assertFalse(Tickets.isLocal("203.0.113.7:4433", own))
        assertFalse(Tickets.isLocal("example.com:443", own))
        assertFalse(Tickets.isLocal("abc:1", own))
        val t = "ferry://pair?v=1&id=x&s=00&n=Mac&a=203.0.113.7:1,192.168.1.5:2"
        assertEquals("ferry://pair?v=1&id=x&s=00&n=Mac&a=192.168.1.5:2", Tickets.localOnly(t, own))
        assertNull(Tickets.localOnly("ferry://pair?v=1&id=x&s=00&n=Mac&a=203.0.113.7:1", own))
        val none = "ferry://pair?v=1&id=x&s=00&n=Mac"
        assertEquals(none, Tickets.localOnly(none, own))
    }
}
