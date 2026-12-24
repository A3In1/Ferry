package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UnlockTest {
    @Test
    fun onlyComputersSwitchedOnWithAKeyMayAsk() {
        assertTrue(Unlock.mayAsk("pc", setOf("pc"), hasKey = true))
        assertFalse(Unlock.mayAsk("pc", setOf("mac"), hasKey = true))
        assertFalse(Unlock.mayAsk("pc", setOf("pc"), hasKey = false))
    }

    @Test
    fun eachComputerHasItsOwnKey() {
        assertEquals("ferry-unlock-abc", Unlock.alias("abc"))
        assertTrue(Unlock.alias("a") != Unlock.alias("b"))
    }
}
