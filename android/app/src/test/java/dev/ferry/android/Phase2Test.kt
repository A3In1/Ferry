package dev.ferry.android

import android.app.Notification
import dev.ferry.core.FfiEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class Phase2Test {
    @Test
    fun shareSheetTakesOnlyWhatAnAppHandsOver() {
        val own = "dev.ferry.android"
        assertTrue(ShareActivity.acceptable("content", "com.android.providers.media.documents", own))
        assertTrue(ShareActivity.acceptable("CONTENT", "com.example.files", own))
        assertFalse(ShareActivity.acceptable("file", "", own)) // /data/data/dev.ferry.android/...
        assertFalse(ShareActivity.acceptable("file", null, own))
        assertFalse(ShareActivity.acceptable("content", "$own.captures", own))
        assertFalse(ShareActivity.acceptable("content", own, own))
        assertFalse(ShareActivity.acceptable("content", null, own))
        assertFalse(ShareActivity.acceptable(null, "com.example.files", own))
    }

    @Test
    fun grantsDefaultOff() {
        assertEquals(emptySet<Grant>(), Grants.read { _, default -> default })
        assertEquals(setOf(Grant.RING), Grants.read { key, default -> if (key == "ring") true else default })
        assertEquals(Grant.entries.size, Grant.entries.map { it.key }.toSet().size) // unique pref keys
    }

    @Test
    fun webUrls() {
        assertTrue(Links.isWebUrl("https://example.com/a?b=c#d"))
        assertTrue(Links.isWebUrl("HTTP://example.com"))
        assertTrue(Links.isWebUrl("https://例え.jp/"))
        assertFalse(Links.isWebUrl("javascript:alert(1)"))
        assertFalse(Links.isWebUrl("file:///etc/passwd"))
        assertFalse(Links.isWebUrl("intent://x#Intent;scheme=http;end"))
        assertFalse(Links.isWebUrl("https://"))
        assertFalse(Links.isWebUrl("https:///path"))
        assertFalse(Links.isWebUrl("example.com"))
        assertFalse(Links.isWebUrl("https://a.com b"))
        assertFalse(Links.isWebUrl(""))
    }

    @Test
    fun sharedTextClassification() {
        assertEquals("https://example.com/x", Links.sharedUrl("  https://example.com/x\n"))
        assertNull(Links.sharedUrl("look at https://example.com/x"))
        assertNull(Links.sharedUrl("https://a.com https://b.com"))
        assertNull(Links.sharedUrl("just some text"))
    }

    @Test
    fun notificationFilter() {
        val me = "dev.ferry.android"
        assertTrue(FerryListener.shouldForward("com.chat", me, 0, "Ann", "hi"))
        assertTrue(FerryListener.shouldForward("com.chat", me, Notification.FLAG_AUTO_CANCEL, "", "hi"))
        assertFalse(FerryListener.shouldForward(me, me, 0, "Ann", "hi"))
        assertFalse(FerryListener.shouldForward("com.chat", me, Notification.FLAG_ONGOING_EVENT, "Ann", "hi"))
        assertFalse(FerryListener.shouldForward("com.chat", me, Notification.FLAG_FOREGROUND_SERVICE, "Ann", "hi"))
        assertFalse(FerryListener.shouldForward("com.chat", me, Notification.FLAG_GROUP_SUMMARY, "Ann", "hi"))
        assertFalse(FerryListener.shouldForward("com.chat", me, Notification.FLAG_LOCAL_ONLY, "Ann", "hi"))
        assertFalse(FerryListener.shouldForward("com.chat", me, 0, " ", ""))
    }

    @Test
    fun unreachableMacKeepsNotificationsButNotStaleEvents() {
        fun n(key: String, text: String = "hi") = FfiEvent.Notification(key, "Chat", "com.chat", "Ann", text, emptyList())
        val battery = FfiEvent.Battery(50u, false)

        // the one that failed goes back first; the battery level isn't worth keeping
        val q = ArrayDeque<FfiEvent>(listOf(battery, n("b")))
        Outbox.keepAfterFailure(q, n("a"))
        assertEquals(listOf(n("a"), n("b")), q.toList())
        Outbox.keepAfterFailure(q, battery)
        assertEquals(listOf(n("a"), n("b")), q.toList())

        // an update replaces the waiting one, and a dismissed one is never shown
        Outbox.supersede(q, n("a", "new")); q.addLast(n("a", "new"))
        assertEquals(listOf(n("b"), n("a", "new")), q.toList())
        Outbox.supersede(q, FfiEvent.NotificationRemoved("b"))
        assertEquals(listOf<FfiEvent>(n("a", "new")), q.toList())

        // dismissed while its send was failing: it doesn't come back
        val gone = ArrayDeque<FfiEvent>(listOf(FfiEvent.NotificationRemoved("c")))
        Outbox.keepAfterFailure(gone, n("c"))
        assertEquals(listOf<FfiEvent>(FfiEvent.NotificationRemoved("c")), gone.toList())
    }

    @Test
    fun boundedQueueDropsOldestNotificationFirst() {
        val q = ArrayDeque<String>()
        listOf("n1", "b1", "n2").forEach { Outbox.pushBounded(q, it, 3) { e -> e.startsWith("n") } }
        Outbox.pushBounded(q, "b2", 3) { it.startsWith("n") }
        assertEquals(listOf("b1", "n2", "b2"), q.toList())
        Outbox.pushBounded(q, "b3", 3) { it.startsWith("n") }
        assertEquals(listOf("b1", "b2", "b3"), q.toList())
        Outbox.pushBounded(q, "b4", 3) { it.startsWith("n") } // nothing droppable: oldest goes
        assertEquals(listOf("b2", "b3", "b4"), q.toList())
    }

    @Test
    fun hiddenMessageIsTheNewestOne() {
        assertTrue(Sms.chatIsNewer(null, 100))
        assertTrue(Sms.chatIsNewer(100_900, 100)) // same second
        assertTrue(Sms.chatIsNewer(90_000, 100))
        assertFalse(Sms.chatIsNewer(101_000, 100))
        assertFalse(Sms.chatIsNewer(null, null))
        assertFalse(Sms.chatIsNewer(100_000, null))
    }
}
