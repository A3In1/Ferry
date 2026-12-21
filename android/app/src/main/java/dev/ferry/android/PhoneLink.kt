package dev.ferry.android

import android.content.Context
import android.util.Log
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiSmsMessage
import dev.ferry.core.extractCode

/**
 * P8.4 Phone Link rule: a Windows computer that says Phone Link handles this phone gets no
 * notifications, texts, codes or calls from Ferry. Files, clipboard, links and Continue on stay.
 * Kept per computer; the computer can switch it back in its own settings.
 */
object PhoneLink {
    private const val PREFS = "phonelink"
    @Volatile internal var linked: Set<String> = emptySet()

    fun load(ctx: Context) {
        linked = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getStringSet("linked", emptySet())!!.toSet()
    }

    fun set(ctx: Context, peerId: String, on: Boolean) {
        val next = if (on) linked + peerId else linked - peerId
        if (next == linked) return
        linked = next
        ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putStringSet("linked", next).apply()
        Log.w(TAG, "Phone Link ${if (on) "handles" else "no longer handles"} ${peerId.take(8)}")
    }

    fun isLinked(peerId: String) = peerId in linked

    /** True when [event] is Phone Link's to show on [peerId], so Ferry doesn't send it. */
    fun handles(peerId: String, event: FfiEvent) = peerId in linked && isPhoneFeature(event)

    fun isPhoneFeature(e: FfiEvent) = when (e) {
        is FfiEvent.Notification, is FfiEvent.NotificationRemoved,
        is FfiEvent.SmsThreads, is FfiEvent.SmsMessages, is FfiEvent.SmsNew, is FfiEvent.SmsRead,
        is FfiEvent.Call, is FfiEvent.CallLog, is FfiEvent.Code -> true
        else -> false
    }
}

/** P8.2: the one-time code in an incoming text, as a Code event (shown 60 s, never stored). */
object Codes {
    const val EXPIRE_S = 60u

    fun of(m: FfiSmsMessage): FfiEvent.Code? {
        if (m.outgoing) return null
        val code = extractCode(m.body) ?: return null
        return FfiEvent.Code(code, m.name.ifEmpty { m.address }, m.dateMs, EXPIRE_S)
    }
}
