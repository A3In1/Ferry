package dev.ferry.android

import dev.ferry.core.FfiEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HotspotTest {
    @Test
    fun detailsRoundTripWithAnyCharacters() {
        for ((ssid, pw) in listOf("Pixel" to "longenough", "a:b\nc" to "x:y:z12345", "Pixel" to "", "Hëllo 📶" to "pass word!")) {
            assertEquals(ssid to pw, Hotspot.decode(Hotspot.encode(ssid, pw)))
        }
    }

    @Test
    fun damagedDetailsReadAsNone() {
        assertNull(Hotspot.decode("".toByteArray()))
        assertNull(Hotspot.decode("x:Pixel".toByteArray()))
        assertNull(Hotspot.decode("99:Pixel".toByteArray()))
        assertNull(Hotspot.decode(":Pixel".toByteArray()))
    }

    @Test
    fun onlyAllowedComputersWithDetailsMayAsk() {
        assertTrue(Hotspot.mayAsk("mac", setOf("mac"), hasDetails = true))
        assertFalse(Hotspot.mayAsk("mac", setOf("pc"), hasDetails = true))
        assertFalse(Hotspot.mayAsk("mac", setOf("mac"), hasDetails = false))
    }

    @Test
    fun aComputerSwitchedOffIsToldToDropTheDetails() {
        val given = setOf("mac")
        assertTrue(Hotspot.mustWithdraw("mac", given, emptySet(), hasDetails = true))
        assertTrue(Hotspot.mustWithdraw("mac", given, setOf("mac"), hasDetails = false))
        assertFalse(Hotspot.mustWithdraw("mac", given, setOf("mac"), hasDetails = true))
        assertFalse("never had them", Hotspot.mustWithdraw("pc", given, emptySet(), hasDetails = true))
    }

    @Test
    fun takingTheHotspotBackWaitsForTheComputer() {
        val back = FfiEvent.HotspotDetails("", "")
        val shared = FfiEvent.HotspotDetails("Pixel", "longenough")
        assertTrue(Outbox.keeps(back))
        assertFalse(Outbox.keeps(shared))
        val q = ArrayDeque<FfiEvent>()
        Outbox.keepAfterFailure(q, back)
        assertEquals(listOf<FfiEvent>(back), q.toList())
        Outbox.supersede(q, shared) // switched on again before it was reached
        assertTrue(q.isEmpty())
    }
}
