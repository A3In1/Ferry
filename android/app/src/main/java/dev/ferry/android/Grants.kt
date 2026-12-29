package dev.ferry.android

import android.Manifest
import android.content.Context
import android.content.SharedPreferences
import android.content.pm.PackageManager
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import dev.ferry.core.FfiEvent
import kotlinx.coroutines.flow.MutableStateFlow

/**
 * What the phone shares with / allows from paired Macs. Every grant starts OFF (Build_Plan §2).
 * [label] and [why] are the switch's text; [short] lists it in the ongoing notification.
 */
enum class Grant(val key: String, val label: String, val short: String, val why: String, val permissions: List<String> = emptyList()) {
    NOTIFICATIONS("notifications", "Notifications", "Notifications", "Show this phone's notifications on your computers, and reply or dismiss them there"),
    MEDIA("media", "Media controls", "Media", "See what's playing here and play, pause or skip from your Mac"),
    CLIPBOARD("clipboard", "Clipboard", "Clipboard", "Text you copy on your computer lands here. To send this phone's clipboard, tap Send clipboard"),
    BATTERY("battery", "Battery level", "Battery", "Show this phone's battery level on your Mac"),
    RING("ring", "Find my phone", "Find my phone", "Let your Mac ring this phone at full volume, even on silent"),
    LINKS("links", "Links", "Links", "Open links from your computer with one tap, and share links from here to it"),
    DND("dnd", "Do Not Disturb", "Do Not Disturb", "Turning Do Not Disturb on or off on one does the same on the other"),
    MESSAGES(
        "messages", "Messages", "Messages", "Read your texts on your computers and send replies you type there",
        listOf(Manifest.permission.READ_SMS, Manifest.permission.RECEIVE_SMS, Manifest.permission.SEND_SMS, Manifest.permission.READ_CONTACTS),
    ),
    CALLS(
        "calls", "Calls", "Calls", "See incoming calls on your computers, answer or decline them there, and see recent calls",
        listOf(Manifest.permission.READ_PHONE_STATE, Manifest.permission.READ_CALL_LOG, Manifest.permission.ANSWER_PHONE_CALLS, Manifest.permission.CALL_PHONE, Manifest.permission.READ_CONTACTS),
    ),
    /** Needs All files access (a special access, not a runtime permission; see [PhoneFiles]). */
    FILES("files", "Files", "Files", "Let your Mac browse this phone's storage and copy files from it"),
    /** P10: needs Developer options and wireless debugging, and the computer's adb key accepted here. */
    REMOTE(
        "remote", "Remote phone", "Remote phone",
        "Use this phone from your Windows and Linux computers, even locked and far away (developer mode: turn on wireless debugging and allow the computer once)",
    ),
    /** P11: the camera runs only while a computer uses it, with Android's camera indicator on. */
    CAMERA(
        "camera", "Camera", "Camera", "Use this phone as a camera on your computers, for video calls",
        listOf(Manifest.permission.CAMERA),
    ),
    /** Phone audio: Android asks again each session (its capture prompt); calls are never shared. */
    SOUND(
        "sound", "Sound", "Sound", "Play this phone's music and video sound on your computers. Android asks each time",
        listOf(Manifest.permission.RECORD_AUDIO),
    ),
}

/**
 * The switches on this screen turn a feature on; each paired computer then needs its own yes
 * ([PeerGrants]). Turning a switch on allows the computers paired at that moment; a computer paired
 * later starts with nothing until it's switched on under that feature.
 */
object Grants {
    private lateinit var prefs: SharedPreferences
    val on = MutableStateFlow<Set<Grant>>(emptySet())

    /** Unset keys read as off. */
    fun read(get: (key: String, default: Boolean) -> Boolean): Set<Grant> =
        Grant.entries.filter { get(it.key, false) }.toSet()

    fun init(ctx: Context) {
        prefs = ctx.getSharedPreferences("grants", Context.MODE_PRIVATE)
        on.value = read(prefs::getBoolean)
        PeerGrants.init(prefs)
    }

    operator fun contains(g: Grant) = g in on.value

    /** On, and Android still grants its runtime permissions / special access (they can be revoked in Settings). */
    fun allowed(ctx: Context, g: Grant) =
        g in this && g.permissions.all(ctx::granted) && (g != Grant.FILES || PhoneFiles.accessGranted())

    /** On, and [peerId] is switched on under it. */
    fun forPeer(peerId: String, g: Grant) = g in this && PeerGrants.has(g.key, peerId)

    /** [allowed], and [peerId] is switched on under it. */
    fun allowedFor(ctx: Context, peerId: String, g: Grant) = allowed(ctx, g) && PeerGrants.has(g.key, peerId)

    fun set(ctx: Context, g: Grant, enabled: Boolean) {
        val was = g in on.value
        prefs.edit { putBoolean(g.key, enabled) }
        on.value = read(prefs::getBoolean)
        // the computers paired now; one paired later starts off until it's switched on under g
        if (enabled && !was) PeerGrants.replace(g.key, Ferry.peers.value.map { it.id })
        if (!enabled) revoked(ctx, g) else when (g) {
            Grant.MEDIA -> FerryListener.instance?.refreshMedia()
            Grant.CALLS -> FerryService.instance?.let(Calls::sync)
            Grant.REMOTE -> RemoteAccess.apply(ctx)
            Grant.CAMERA -> PhoneCamera.apply(ctx)
            Grant.SOUND -> PhoneAudio.apply(ctx)
            else -> {}
        }
    }

    /** One computer switched on or off under [g] (which stays on for the others). */
    fun setPeer(ctx: Context, g: Grant, peerId: String, allowed: Boolean) {
        PeerGrants.set(g.key, peerId, allowed)
        when (g) {
            Grant.REMOTE -> RemoteAccess.apply(ctx)
            Grant.CAMERA -> PhoneCamera.apply(ctx)
            Grant.SOUND -> PhoneAudio.apply(ctx)
            Grant.MEDIA -> if (!allowed) Outbox.sendAlways(peerId, FerryListener.CLEARED)
            else -> {}
        }
    }

    fun allOff(ctx: Context) {
        val was = on.value
        prefs.edit { Grant.entries.forEach { putBoolean(it.key, false) } }
        on.value = emptySet()
        was.forEach { revoked(ctx, it) }
    }

    private fun revoked(ctx: Context, g: Grant) {
        if (g == Grant.MEDIA) Ferry.peers.value.forEach { Outbox.sendAlways(it.id, FerryListener.CLEARED) } // clear the computers' stale now-playing
        PeerGrants.replace(g.key, emptyList())
        when (g) {
            Grant.RING -> Ringer.stop(ctx)
            Grant.CALLS -> FerryService.instance?.let(Calls::sync)
            Grant.REMOTE -> RemoteAccess.apply(ctx)
            Grant.CAMERA -> PhoneCamera.apply(ctx)
            Grant.SOUND -> PhoneAudio.apply(ctx)
            else -> {}
        }
    }

    /** The feature an event from this phone belongs to: a computer gets it only when switched on under it. */
    fun of(e: FfiEvent): Grant? = when (e) {
        is FfiEvent.Notification, is FfiEvent.NotificationRemoved -> Grant.NOTIFICATIONS
        is FfiEvent.NowPlaying -> Grant.MEDIA
        is FfiEvent.Battery -> Grant.BATTERY
        is FfiEvent.SmsThreads, is FfiEvent.SmsMessages, is FfiEvent.SmsNew, is FfiEvent.SmsRead, is FfiEvent.Code -> Grant.MESSAGES
        is FfiEvent.Call, is FfiEvent.CallLog -> Grant.CALLS
        is FfiEvent.Dnd -> Grant.DND
        is FfiEvent.Clipboard, is FfiEvent.ClipboardItem -> Grant.CLIPBOARD
        is FfiEvent.Link -> Grant.LINKS
        is FfiEvent.FsList -> Grant.FILES
        else -> null
    }

    /** Whether [peerId] may get [e] from this phone. */
    fun mayGet(peerId: String, e: FfiEvent) = of(e)?.let { forPeer(peerId, it) } ?: true
}

/**
 * Which paired computers each feature (a [Grant]'s key, or [CONTROL] for Share Cursor) is switched on
 * for. A computer paired after a feature was turned on starts off under it; forgetting a computer
 * drops it everywhere.
 */
object PeerGrants {
    /** Share Cursor: tapping and typing on this phone (the Ferry control accessibility service). */
    const val CONTROL = "control"
    private const val MIGRATED = "peer_grants_v1"
    private var prefs: SharedPreferences? = null
    val allowed = MutableStateFlow<Map<String, Set<String>>>(emptyMap())

    private val keys get() = Grant.entries.map { it.key } + CONTROL

    /** Files kept its list under this name before the other features had one. */
    private fun prefKey(key: String) = if (key == Grant.FILES.key) "files_peers" else "peers_$key"

    fun init(p: SharedPreferences) {
        prefs = p
        allowed.value = keys.associateWith { p.getStringSet(prefKey(it), emptySet()).orEmpty().toSet() }
    }

    fun peers(key: String) = allowed.value[key].orEmpty()

    fun has(key: String, peerId: String) = peerId in peers(key)

    fun set(key: String, peerId: String, on: Boolean) = replace(key, if (on) peers(key) + peerId else peers(key) - peerId)

    fun replace(key: String, peers: Collection<String>) {
        val s = peers.toSet()
        prefs?.edit { putStringSet(prefKey(key), s) }
        allowed.value = allowed.value + (key to s)
    }

    fun forget(peerId: String) = keys.forEach { if (has(it, peerId)) set(it, peerId, false) }

    /**
     * Once, the first time the paired computers are known: before these lists, a switch that was on
     * applied to every computer, so the computers paired then keep what they had. Files had its own list.
     */
    fun migrate(on: Set<Grant>, paired: List<String>) {
        val p = prefs ?: return
        if (p.getBoolean(MIGRATED, false)) return
        upgrade(on, paired).forEach { (k, v) -> replace(k, v) }
        p.edit { putBoolean(MIGRATED, true) }
    }

    /** What [migrate] keeps: every switch that is on (and Share Cursor), for the computers paired now. */
    fun upgrade(on: Set<Grant>, paired: List<String>): Map<String, Set<String>> =
        (on - Grant.FILES).associate { it.key to paired.toSet() } + (CONTROL to paired.toSet())
}

fun Context.granted(permission: String) = ContextCompat.checkSelfPermission(this, permission) == PackageManager.PERMISSION_GRANTED
