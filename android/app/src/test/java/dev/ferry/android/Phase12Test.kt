package dev.ferry.android

import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiMigrateMoved
import dev.ferry.core.FfiMigrateSkipped
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class Phase12Test {
    @Test
    fun repeatingEventDurations() {
        assertEquals(86_400_000L, Migrate.durationMs("P1D", true))
        assertEquals(3_600_000L, Migrate.durationMs("PT3600S", false))
        assertEquals(5_400_000L, Migrate.durationMs("PT1H30M", false))
        assertEquals(86_400_000L, Migrate.durationMs(null, true))
        assertEquals("WEEKLY", Migrate.repeatOf("FREQ=WEEKLY;BYDAY=MO"))
        assertEquals("", Migrate.repeatOf("FREQ=SECONDLY"))
        assertEquals("", Migrate.repeatOf(null))
    }

    @Test
    fun reportSummaryNamesTheOfficialRoute() {
        val r = FfiEvent.MigrateReport(
            listOf(FfiMigrateMoved("photos", 3u, 30u)),
            listOf(FfiMigrateSkipped("Messages", 0u, "Only setup tools move them", "Move to iOS")),
            false,
        )
        val s = summary(r)
        assertTrue(s.startsWith("Stopped before the end"))
        assertTrue(s.contains("3 photos moved"))
        assertTrue(s.contains("Messages: Only setup tools move them. Move to iOS"))
    }

    @Test
    fun theNewPhoneAsksToWrite() {
        assertTrue(android.Manifest.permission.WRITE_CONTACTS in permissionsFor(true))
        assertTrue(android.Manifest.permission.WRITE_CONTACTS !in permissionsFor(false))
    }
}
