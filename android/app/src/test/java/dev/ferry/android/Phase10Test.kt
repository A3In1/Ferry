package dev.ferry.android

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class Phase10Test {
    @Test
    fun remotePhoneIsOffAndNeverBulkEnabled() {
        // every grant reads off until turned on, Remote phone included
        assertFalse(Grant.REMOTE in Grants.read { _, d -> d })
        assertEquals("Remote phone", Grant.REMOTE.label)
    }
}
