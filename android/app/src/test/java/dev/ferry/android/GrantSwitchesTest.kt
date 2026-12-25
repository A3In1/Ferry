package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Test

class GrantSwitchesTest {
    @Test
    fun everyGrantHasOneSwitch() {
        // Files has its own section
        assertEquals(Grant.entries.sorted(), (BASICS + MESSAGES_AND_CALLS + USE_FROM_COMPUTER + Grant.FILES).sorted())
    }

    @Test
    fun everyGrantThatAsksAndroidExplainsWhy() {
        val asks = Grant.entries.filter { it.permissions.isNotEmpty() }.toSet()
        assertEquals(asks, MainActivity.ASK_WHY.keys)
        assertEquals(asks, MainActivity.ASK_NAMES.keys)
    }
}
