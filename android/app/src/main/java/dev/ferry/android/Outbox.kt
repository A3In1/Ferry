package dev.ferry.android

import android.util.Log
import dev.ferry.core.FfiEvent
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import java.util.concurrent.ConcurrentHashMap

/**
 * Fire-and-forget event sending to paired Macs. One lane per peer: a bounded queue drained by
 * one coroutine, so events to a peer stay in order and callers never wait on the network.
 * A failed send (up to ~10 s for an unreachable peer) parks the peer: notifications, texts and taking the
 * hotspot back wait and are tried again (after 30 s, then less often, or at once when the peer shows up); the rest is dropped,
 * because it would be stale by then (a ringing call, the battery, what's playing).
 */
object Outbox {
    private const val CAP = 64
    private const val DOWN_MS = 30_000L
    private const val MAX_DOWN_MS = 5 * 60_000L

    private class Lane {
        val q = ArrayDeque<FfiEvent>()
        val wake = Channel<Unit>(Channel.CONFLATED)
        val retry = Channel<Unit>(Channel.CONFLATED)
        @Volatile var down = false
    }

    private val lanes = ConcurrentHashMap<String, Lane>()
    private val backoff = Backoff(DOWN_MS, MAX_DOWN_MS)

    /** To every paired computer switched on for the event's feature. Callers check the switch first. */
    fun broadcast(event: FfiEvent) = Ferry.peers.value.forEach { send(it.id, event) }

    /** To [peerId], only if it's switched on for the event's feature ([Grants.mayGet]). */
    fun send(peerId: String, event: FfiEvent) {
        if (!Grants.mayGet(peerId, event)) return
        sendAlways(peerId, event)
    }

    /** To [peerId] whatever the switches say: only for clearing what a computer shows. */
    fun sendAlways(peerId: String, event: FfiEvent) {
        if (PhoneLink.handles(peerId, event)) return
        val lane = lanes.computeIfAbsent(peerId) { Lane().also { drain(peerId, it) } }
        synchronized(lane.q) {
            supersede(lane.q, event)
            if (lane.down && !keeps(event)) return
            pushBounded(lane.q, event, CAP) { it is FfiEvent.Notification }
        }
        lane.wake.trySend(Unit)
    }

    /** [peerId] (null: any peer) may be reachable again: send what's waiting now. */
    fun retryNow(peerId: String? = null) = lanes.forEach { (id, lane) ->
        if ((peerId == null || id == peerId) && lane.down) {
            lane.down = false
            lane.retry.trySend(Unit)
        }
    }

    private fun drain(peerId: String, lane: Lane) = Ferry.scope.launch {
        for (u in lane.wake) {
            while (true) {
                val e = synchronized(lane.q) { lane.q.removeFirstOrNull() } ?: break
                val node = Ferry.node.value ?: continue // stopped: drop
                if (!wanted(peerId, e)) continue
                try {
                    node.sendEvent(peerId, e)
                    backoff.reset(peerId)
                    if (isWithdrawal(e)) Hotspot.withdrawn(peerId)
                } catch (ex: CancellationException) {
                    throw ex
                } catch (ex: Exception) {
                    lane.retry.tryReceive() // a retry asked for before this failure is used up
                    lane.down = true
                    val waiting = synchronized(lane.q) { keepAfterFailure(lane.q, e); lane.q.size }
                    val ms = backoff.next(peerId)
                    Log.w(TAG, "event to ${peerId.take(8)} failed, trying again in ${ms / 1000} s ($waiting waiting): ${ex.text()}")
                    withTimeoutOrNull(ms) { lane.retry.receive() }
                    lane.down = false
                }
            }
        }
    }

    /** Worth delivering late: it's still true, and the person would miss it. */
    fun keeps(e: FfiEvent) = e is FfiEvent.Notification || e is FfiEvent.NotificationRemoved || e is FfiEvent.SmsNew || isWithdrawal(e)

    /** Tells a computer to drop this phone's hotspot details. */
    private fun isWithdrawal(e: FfiEvent) = e is FfiEvent.HotspotDetails && e.ssid.isEmpty()

    /** The switches may have been turned off, or the computer forgotten, while [e] waited. */
    private fun wanted(peerId: String, e: FfiEvent) = !keeps(e) || (Ferry.peers.value.any { it.id == peerId } && when (e) {
        is FfiEvent.Notification, is FfiEvent.SmsNew -> Grants.mayGet(peerId, e)
        else -> true
    })

    private fun keyOf(e: FfiEvent) = when (e) {
        is FfiEvent.Notification -> e.key
        is FfiEvent.NotificationRemoved -> e.key
        is FfiEvent.HotspotDetails -> "hotspot" // sharing it and taking it back: only the last counts
        else -> null
    }

    /** Drops what [e] makes pointless: an older version of the same notification or hotspot, or one since dismissed. */
    fun supersede(q: ArrayDeque<FfiEvent>, e: FfiEvent) {
        val key = keyOf(e) ?: return
        q.removeAll { keyOf(it) == key }
    }

    /** After sending [failed] failed: what's worth keeping stays, [failed] first unless something newer replaced it. */
    fun keepAfterFailure(q: ArrayDeque<FfiEvent>, failed: FfiEvent) {
        q.removeAll { !keeps(it) }
        val key = keyOf(failed)
        if (keeps(failed) && (key == null || q.none { keyOf(it) == key }) && q.size < CAP) q.addFirst(failed)
    }

    /** Adds [e]; when full, drops the oldest [droppable] item (else the oldest item). */
    fun <T> pushBounded(q: ArrayDeque<T>, e: T, cap: Int, droppable: (T) -> Boolean) {
        if (q.size >= cap) {
            val i = q.indexOfFirst(droppable)
            q.removeAt(if (i >= 0) i else 0)
        }
        q.addLast(e)
    }
}
