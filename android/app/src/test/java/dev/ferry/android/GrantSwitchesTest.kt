package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Test

class GrantSwitchesTest {
    @Test
    fun everyGrantHasOneSwitch() {
        assertEquals(Grant.entries.sorted(), (TO_COMPUTER + BOTH_WAYS + COMPUTER_USES).sorted())
    }

    @Test
    fun everyGrantThatAsksAndroidExplainsWhy() {
        val asks = Grant.entries.filter { it.permissions.isNotEmpty() }.toSet()
        assertEquals(asks, MainActivity.ASK_WHY.keys)
        assertEquals(asks, MainActivity.ASK_NAMES.keys)
    }
}
