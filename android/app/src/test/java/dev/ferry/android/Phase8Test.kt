package dev.ferry.android

import dev.ferry.core.FfiCallState
import dev.ferry.core.FfiEvent
import org.junit.After
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class Phase8Test {
    @After fun reset() { PhoneLink.linked = emptySet() }

    @Test
    fun phoneLinkTakesPhoneFeaturesOnly() {
        PhoneLink.linked = setOf("win")
        for (e in listOf(
            FfiEvent.Code("123456", "Bank", 1L, 60u),
            FfiEvent.Call(FfiCallState.RINGING, "+1555", "Ana"),
            FfiEvent.NotificationRemoved("k"),
            FfiEvent.SmsRead(3L),
        )) {
            assertTrue("$e", PhoneLink.handles("win", e))
            assertFalse("$e to a computer without Phone Link", PhoneLink.handles("mac", e))
        }
        // files, clipboard, links and Continue on stay Ferry's
        for (e in listOf(FfiEvent.Link("https://example.com"), FfiEvent.Clipboard("x"), FfiEvent.Battery(50u, false), FfiEvent.PhoneLinkState(true))) {
            assertFalse("$e", PhoneLink.handles("win", e))
        }
    }
}
