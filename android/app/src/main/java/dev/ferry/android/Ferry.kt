package dev.ferry.android

import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.text.format.Formatter
import android.util.Log
import android.widget.Toast
import dev.ferry.android.screen.Screen
import dev.ferry.core.FerryDelegate
import dev.ferry.core.FerryException
import dev.ferry.core.FerryNode
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiFileEvent
import dev.ferry.core.FfiNotice
import dev.ferry.core.FfiPeer
import dev.ferry.core.FfiPurpose
import dev.ferry.core.FfiUpgradeOutcome
import dev.ferry.core.FfiSource
import dev.ferry.core.ScreenStream
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.io.File

const val TAG = "Ferry"

/** A line in the app's recent activity; [progress] 0..1 while a transfer runs. */
data class Recent(val id: String, val text: String, val progress: Float? = null)

class PairPrompt(val peerName: String, val code: String) {
    val answer = CompletableDeferred<Boolean>()
}

/** A file to send: an open fd (pins what was validated), or a [path] the core opens (folder downloads: one fd per file won't scale). */
class Source(val pfd: ParcelFileDescriptor?, val name: String?, val path: String? = null)

/**
 * Process-wide state shared by [FerryService] (which owns the node) and the UI.
 * Work launched in [scope] outlives activities; the foreground service keeps the process alive.
 */
object Ferry {
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)

    val node = MutableStateFlow<FerryNode?>(null)
    val status = MutableStateFlow("Starting…")
    val usbListening = MutableStateFlow(false)
    val peers = MutableStateFlow<List<FfiPeer>>(emptyList())
    /** Paired peers whose presence tag we saw on the LAN. */
    val nearby = MutableStateFlow<Set<String>>(emptySet())
    /** Paired peer with a live Bluetooth bridge (see [Ble]), if any. */
    val ble = MutableStateFlow<String?>(null)
    /** Paired peers with a live USB cable link (polled by [FerryService]). */
    val usb = MutableStateFlow<Set<String>>(emptySet())
    /** Paired peers whose live session runs across the internet, e.g. on mobile data (same poll). */
    val internet = MutableStateFlow<Set<String>>(emptySet())
    /** A pairing started here is in progress. */
    val pairing = MutableStateFlow(false)
    /** A ferry://pair link opened from outside the app, waiting for the user's tap (S5: never auto-pairs). */
    val linkTicket = MutableStateFlow<String?>(null)
    val recent = MutableStateFlow<List<Recent>>(emptyList())
    val prompt = MutableStateFlow<PairPrompt?>(null)

    /** Started MainActivity instances; written on the main thread only. */
    @Volatile var uiVisible = 0

    /** Last node shutdown, so a quick restart doesn't race the old node for the data dir. */
    @Volatile var shutdownJob: Job? = null

    fun incomingDir(ctx: Context) = File(ctx.getExternalFilesDir(null) ?: ctx.filesDir, "incoming")

    fun peerName(peerId: String) = peers.value.firstOrNull { it.id == peerId }?.name ?: "your computer"

    fun refreshPeers() {
        val n = node.value
        peers.value = n?.peers() ?: emptyList()
        if (n != null) PeerGrants.migrate(Grants.on.value, peers.value.map { it.id })
        // a computer paired later gets none of these until it's switched on under them
        n?.setRemotePhonePeers(allowedPeers(Grant.REMOTE))
        n?.setCameraPeers(allowedPeers(Grant.CAMERA))
        n?.setAudioPeers(allowedPeers(Grant.SOUND))
    }

    /** The paired computers switched on under [g], while [g] is on. */
    fun allowedPeers(g: Grant) = if (g in Grants) peers.value.map { it.id }.filter { PeerGrants.has(g.key, it) } else emptyList()

    fun put(id: String, text: String, progress: Float? = null) = recent.update { list ->
        val r = Recent(id, text, progress)
        val i = list.indexOfFirst { it.id == id }
        if (i >= 0) list.toMutableList().also { it[i] = r } else (listOf(r) + list).take(5)
    }

    /** How [peerId] is reachable right now, best first: "Wi-Fi", "USB", "Bluetooth", "the internet". */
    fun links(peerId: String, nearby: Set<String>, usb: Set<String>, ble: String?, internet: Set<String>) = buildList {
        if (peerId in nearby) add("Wi-Fi")
        if (peerId in usb) add("USB")
        if (peerId == ble) add("Bluetooth")
        if (peerId in internet) add("the internet")
    }

    /** The running node, waiting briefly if the service is still starting it. */
    suspend fun awaitNode() = withTimeoutOrNull(30_000) { node.filterNotNull().first() }

    fun pair(ctx: Context, ticket: String) {
        // Android 17 without local network access: the ticket's addresses can't be dialed, so
        // let the person pick the Mac from Android's list, then pair at the addresses it gives.
        if (!Lan.allowed(ctx) && Build.VERSION.SDK_INT >= 37) {
            val id = Tickets.id(ticket) ?: return pairNow(ctx, ticket)
            toast(ctx, "Pick your computer in the list Android shows")
            var stop: (() -> Unit)? = null
            stop = Lan.pick(ctx) { txt, addrs ->
                val dev = node.value?.parsePairingTxt(txt) ?: return@pick
                if (dev.id != id) return@pick toast(ctx, "That's not the computer showing this code. Pick ${Tickets.target(ticket) ?: "it"}.")
                stop?.invoke()
                pairNow(ctx, Tickets.withAddrs(ticket, addrs))
            }
            return
        }
        pairNow(ctx, ticket)
    }

    /** Android 17 without local network access: find a paired Mac through Android's device list. */
    fun findMac(ctx: Context) {
        if (Build.VERSION.SDK_INT < 37) return
        var stop: (() -> Unit)? = null
        stop = Lan.pick(ctx) { txt, addrs ->
            val n = node.value ?: return@pick
            val peer = n.matchPresence(txt)
            if (peer == null) return@pick toast(ctx, "That isn't one of your paired computers.")
            stop?.invoke()
            catching { n.addPeerAddrs(peer, addrs) }
            scope.launch {
                catching { n.checkIn(peer) }
                    .onSuccess { nearby.update { it + peer }; toast(ctx, "Connected to ${peerName(peer)}") }
                    .onFailure { toast(ctx, "Couldn't reach ${peerName(peer)}. ${it.friendly()}") }
            }
        }
    }

    private fun pairNow(ctx: Context, ticket: String) {
        val app = ctx.applicationContext
        if (!pairing.compareAndSet(false, true)) return toast(app, "Already pairing. Finish that one first.")
        toast(app, "Pairing with your computer…")
        scope.launch {
            try {
                val node = awaitNode() ?: return@launch toast(app, NOT_RUNNING)
                catching { node.pairWithTicket(ticket) }
                    .onSuccess { refreshPeers(); toast(app, "Paired with ${it.name}") }
                    .onFailure { Log.w(TAG, "pairing failed: ${it.text()}"); toast(app, "Couldn't pair. ${it.friendly()}") }
            } finally {
                pairing.value = false
            }
        }
    }

    fun forget(ctx: Context, peer: FfiPeer) = scope.launch(Dispatchers.Main) {
        Hotspot.withdrawNow(peer.id) // nothing can be sent to it once it's forgotten
        try {
            node.value?.forgetPeer(peer.id)
        } catch (e: Exception) {
            Log.w(TAG, "forget ${peer.name}: ${e.text()}")
            return@launch toast(ctx, "Couldn't forget ${peer.name}. ${e.friendly()}")
        }
        PeerGrants.forget(peer.id)
        Hotspot.forget(peer.id)
        Photos.set(peer.id, false)
        Unlock.forget(peer.id)
        nearby.update { it - peer.id }
        usb.update { it - peer.id }
        if (ble.value == peer.id) Ble.stopBridge()
        refreshPeers()
        toast(ctx, "Forgot ${peer.name}. To use it again, pair from the computer.")
    }

    /**
     * Opens the documents now, while the calling activity still holds the URI grant; an open
     * fd stays readable after the grant ends. Runs on IO (providers may block). Not cancellable:
     * the caller's scope ending mid-way would otherwise drop the opened fds unclosed.
     */
    suspend fun open(ctx: Context, uris: List<Uri>): List<Source> = withContext(Dispatchers.IO + NonCancellable) {
        uris.mapNotNull { uri -> openOne(ctx, uri) }
    }

    private fun openOne(ctx: Context, uri: Uri): Source? = try {
        ctx.contentResolver.openFileDescriptor(uri, "r")?.let { pfd ->
            try {
                Source(pfd, ctx.firstString(uri, OpenableColumns.DISPLAY_NAME) ?: uri.lastPathSegment)
            } catch (e: Exception) {
                pfd.close()
                throw e
            }
        }
    } catch (e: Exception) {
        Log.w(TAG, "can't open $uri", e)
        null
    }

    /**
     * Sends in [scope] so it survives leaving the UI; closes the fds when done. One notification
     * follows the send from "Sending…" to its result, with Cancel (see [Transfers]).
     */
    fun send(ctx: Context, peer: FfiPeer, files: List<Source>) {
        val app = ctx.applicationContext
        if (files.isEmpty()) return toast(app, "Couldn't open the selected files. Try picking them again.")
        if (bluetoothOnly(peer.id)) toast(app, "Connected over Bluetooth only, so big files are slow. Join the same Wi-Fi as your computer to speed it up.")
        val tid = TransferProgress.newId() // ours, so Cancel works before the core's first event
        Transfers.sending(app, tid, peer.name, files.map { it.name ?: "file" })
        scope.launch {
            try {
                val node = awaitNode() ?: error(NOT_RUNNING)
                // The core opens the path itself; /proc/self/fd/N reopens our fd.
                val r = node.sendNamed(peer.id, files.map { FfiSource(it.path ?: "/proc/self/fd/${it.pfd!!.fd}", it.name) }, tid)
                val size = Formatter.formatShortFileSize(app, r.bytesSent.toLong())
                Transfers.sent(app, tid, "Sent ${count(r.filesSent.toInt(), "file")} to ${peer.name}", "$size in ${"%.1f".format(r.elapsedMs.toLong() / 1000.0)} s")
            } catch (e: CancellationException) {
                throw e
            } catch (e: FerryException.Cancelled) {
                Transfers.sendCancelled(app, tid, e.byPeer)
            } catch (e: Exception) {
                Log.w(TAG, "send to ${peer.name} failed: ${e.text()}")
                // P7.2: an iPhone only receives while Ferry is open on it
                val hint = if (peer.platform == "ios" || peer.platform == "ipados") "Open Ferry on ${peer.name}, then try again." else e.friendly()
                Transfers.sendFailed(app, tid, "Couldn't send to ${peer.name}", hint)
            } finally {
                files.forEach { runCatching { it.pfd?.close() } }
            }
        }
    }

    /** From the file picker or share sheet: opens [uris] (while the caller holds their grant), sends, and says so. */
    suspend fun sendPicked(ctx: Context, peer: FfiPeer, uris: List<Uri>) {
        if (!fastLinkOrFallback(ctx, peer, uris)) return
        val files = open(ctx, uris)
        send(ctx, peer, files)
        if (files.isEmpty()) return
        val skipped = uris.size - files.size
        toast(ctx, "Sending ${count(files.size, "file")} to ${peer.name}…" + if (skipped > 0) " Couldn't open ${count(skipped, "other file")}." else "")
    }

    /**
     * A user-initiated event to every paired Mac. The caller is a visible activity, so it starts
     * the service; this waits for the node first. Toasts [done] once queued.
     */
    fun sendEvent(ctx: Context, event: FfiEvent, done: String) {
        val app = ctx.applicationContext
        FerryService.start(app)
        scope.launch {
            val node = awaitNode() ?: return@launch toast(app, NOT_RUNNING)
            refreshPeers()
            val macs = peers.value.filter { Grants.mayGet(it.id, event) }
            if (peers.value.isEmpty()) return@launch toast(app, "No computer is paired yet. Open Ferry to pair one.")
            if (macs.isEmpty()) return@launch toast(app, "No computer is switched on for this under Sharing in Ferry")
            // The user is waiting: send directly (not via Outbox, which drops while a Mac is parked)
            // and report what really happened.
            val errors = macs.mapNotNull { p ->
                catching { node.sendEvent(p.id, event) }.exceptionOrNull()?.also { Log.w(TAG, "send to ${p.name} failed: ${it.text()}") }
            }
            toast(app, if (errors.size < macs.size) done else errors.first().friendly())
        }
    }

    /** Reached only through the Bluetooth bridge (no Wi-Fi presence). */
    fun bluetoothOnly(peerId: String) = ble.value == peerId && peerId !in nearby.value

    /**
     * P5: a big send over Bluetooth alone first asks for a direct Wi-Fi link (this phone hosts,
     * the Mac asks its user and joins). If none opens, P5.4: offer to send over Bluetooth anyway
     * or share another way (the system share sheet, e.g. Quick Share). False = don't send here.
     */
    private suspend fun fastLinkOrFallback(ctx: Context, peer: FfiPeer, uris: List<Uri>): Boolean {
        if (!bluetoothOnly(peer.id)) return true
        val size = Direct.totalSize(ctx, uris)
        if (size < Direct.MIN_BYTES) return true
        val node = awaitNode() ?: return true
        toast(ctx, "Opening a fast link with ${peer.name}…")
        val outcome = catching { node.requestDirectLink(peer.id, FfiPurpose.FILES, size.toULong()) }.getOrNull()
        if (outcome == FfiUpgradeOutcome.UP) return true
        val activity = ctx as? android.app.Activity ?: return true
        return when (Direct.askFallback(activity, peer.name, Formatter.formatShortFileSize(ctx, size), outcome)) {
            Direct.Fallback.BLUETOOTH -> true
            Direct.Fallback.SHARE -> { Direct.shareElsewhere(activity, uris); false }
            Direct.Fallback.CANCEL -> false
        }
    }

    const val NOT_RUNNING = "Ferry isn't running. Open the app and try again."

    fun toast(ctx: Context, text: String) {
        scope.launch(Dispatchers.Main) { Toast.makeText(ctx.applicationContext, text, Toast.LENGTH_LONG).show() }
    }
}

/** Callbacks from Rust worker threads. */
class Bridge(private val ctx: Context) : FerryDelegate {
    override fun onFileEvent(event: FfiFileEvent) = Transfers.offer(event)

    /** Mac → phone events; each acts only if its grant is on. Hops to main (listener, ringer, clipboard live there). */
    override fun onEvent(peerId: String, event: FfiEvent) {
        Outbox.retryNow(peerId) // it can reach us, so what it missed can go
        Ferry.scope.launch(Dispatchers.Main) {
            try {
                handle(peerId, event)
            } catch (e: Exception) {
                Log.e(TAG, "event ${event::class.simpleName}", e) // the kind only: its content is private
            }
        }
    }

    private fun handle(peerId: String, e: FfiEvent) {
        val from = Ferry.peerName(peerId)
        when (e) {
            is FfiEvent.NotificationAction -> if (Grants.forPeer(peerId, Grant.NOTIFICATIONS)) FerryListener.instance?.act(e)
            is FfiEvent.MediaCommand -> if (Grants.forPeer(peerId, Grant.MEDIA)) FerryListener.instance?.media(e.cmd)
            is FfiEvent.Clipboard -> if (Grants.forPeer(peerId, Grant.CLIPBOARD)) Clip.fromMac(ctx, e.text)
            is FfiEvent.ClipboardItem -> if (Grants.forPeer(peerId, Grant.CLIPBOARD)) Clip.fromComputer(ctx, e)
            is FfiEvent.PhoneLinkState -> PhoneLink.set(ctx, peerId, e.linked)
            is FfiEvent.Ring -> if (Grants.forPeer(peerId, Grant.RING)) { if (e.start) Ringer.start(ctx, from) else Ringer.stop(ctx) }
            is FfiEvent.Link -> if (Grants.forPeer(peerId, Grant.LINKS) && Links.isWebUrl(e.url)) Notifs.link(ctx, from, e.url)
            is FfiEvent.SmsThreadsRequest -> reply(peerId, Grant.MESSAGES) { Sms.threads(ctx, e.limit) }
            is FfiEvent.SmsMessagesRequest -> reply(peerId, Grant.MESSAGES) { Sms.messages(ctx, e.threadId, e.limit) }
            // Every Mac (the sender too) shows the sent text.
            is FfiEvent.SmsSend -> io(peerId, Grant.MESSAGES, "sms send failed") {
                Sms.send(ctx, e.address, e.body)?.let { Outbox.broadcast(FfiEvent.SmsNew(it)) }
            }
            is FfiEvent.SmsMarkRead -> io(peerId, Grant.MESSAGES, "sms mark read failed") { SmsReads.markRead(ctx, e.threadId) }
            is FfiEvent.CallCommand -> if (Grants.allowedFor(ctx, peerId, Grant.CALLS)) Calls.command(ctx, e.cmd)
            is FfiEvent.CallDial -> if (Grants.allowedFor(ctx, peerId, Grant.CALLS)) Calls.dial(ctx, e.number)
            is FfiEvent.CallLogRequest -> reply(peerId, Grant.CALLS) { Calls.log(ctx, e.limit) }
            // Files answers with an error (not silence) when off, so the Mac can say why.
            is FfiEvent.FsListRequest -> PhoneFiles.onList(peerId, e.path)
            is FfiEvent.FsGet -> PhoneFiles.onGet(ctx, peerId, e.paths)
            is FfiEvent.WifiNetwork -> Wifi.fromMac(ctx, from, e.ssid, e.password) // Android's own dialog is the consent
            is FfiEvent.Dnd -> if (Grants.forPeer(peerId, Grant.DND)) Dnd.fromMac(ctx, from, e.on)
            // Instant hotspot: only computers switched on under Instant hotspot, with details saved
            is FfiEvent.HotspotRequest -> Hotspot.fromComputer(ctx, peerId, from, e.automatic)
            // Photos and scans: answered (with a note) when the computer isn't allowed under Photos and scans
            is FfiEvent.PhotoListRequest -> Photos.onList(ctx, peerId, e.limit)
            is FfiEvent.PhotoGet -> Photos.onGet(ctx, peerId, e.ids)
            is FfiEvent.CaptureRequest -> Photos.onCapture(ctx, peerId, from, e.scan, e.id, e.name)
            // Unlocking a computer: answered with a no at once unless that computer is on under Unlock
            is FfiEvent.UnlockRequest -> Unlock.fromComputer(ctx, peerId, from, e.challenge, e.account, e.timeMs)
            // Phone → Mac kinds; a Mac shouldn't send them.
            is FfiEvent.Notification, is FfiEvent.NotificationRemoved, is FfiEvent.NowPlaying, is FfiEvent.Battery,
            is FfiEvent.SmsThreads, is FfiEvent.SmsMessages, is FfiEvent.SmsNew, is FfiEvent.SmsRead, is FfiEvent.Call, is FfiEvent.CallLog, is FfiEvent.FsList, is FfiEvent.PhoneRunning,
            is FfiEvent.Code, is FfiEvent.HotspotDetails, is FfiEvent.PhotoList, is FfiEvent.CaptureResult,
            is FfiEvent.UnlockEnroll, is FfiEvent.UnlockAnswer -> {}
            // P12: the old phone's report, shown on the new-phone screen
            is FfiEvent.MigrateReport -> NewPhoneReport.last.value = e
            // the phone as a remote: the computer's saved commands and how one went
            is FfiEvent.CommandList -> PhoneRemote.onCommands(peerId, e)
            is FfiEvent.CommandResult -> PhoneRemote.onResult(ctx, peerId, e)
            is FfiEvent.CommandListRequest, is FfiEvent.RunCommand -> {}
        }
    }

    /** Answers a Mac's request, only while [g] is allowed; else no reply. */
    private fun reply(peerId: String, g: Grant, make: () -> FfiEvent) =
        io(peerId, g, "can't answer for ${g.short}") { Outbox.send(peerId, make()) }

    /** Runs [work] off the main thread (provider queries, SmsManager), only while [g] is allowed for [peerId]. */
    private fun io(peerId: String, g: Grant, failure: String, work: () -> Unit) {
        if (!Grants.allowedFor(ctx, peerId, g)) return
        Ferry.scope.launch(Dispatchers.IO) {
            try {
                work()
            } catch (e: Exception) {
                Log.w(PHONE_TAG, failure, e)
            }
        }
    }

    override fun onScreenStream(peerId: String, stream: ScreenStream) = Screen.open(ctx, peerId, stream)

    override fun onNotice(notice: FfiNotice) {
        when (notice) {
            // After forgetting a Mac: advertise the new presence tag now, not at the next 15-min round.
            is FfiNotice.PresenceChanged -> Ferry.scope.launch(Dispatchers.Main) { FerryService.instance?.readvertise() }
            // P10: the indicator while a computer uses this phone remotely
            is FfiNotice.RemotePhone -> Ferry.scope.launch(Dispatchers.Main) {
                RemoteAccess.indicator(ctx, Ferry.peerName(notice.peerId), notice.active)
            }
            // P11: the camera service's own notification is the indicator
            is FfiNotice.Camera -> {}
            // The phone scans and types; it doesn't show tickets or codes.
            is FfiNotice.TicketReplaced, is FfiNotice.WrongCode, is FfiNotice.CodeBurnt -> {}
        }
    }

    override suspend fun confirmPairing(peerName: String, code: String): Boolean {
        val p = PairPrompt(peerName, code)
        // shortcut: one prompt at a time; a second concurrent pairing is refused.
        if (!Ferry.prompt.compareAndSet(null, p)) return false
        // No Ferry screen showing: the notification opens MainActivity, which shows the prompt.
        if (Ferry.uiVisible == 0) Notifs.pairPrompt(ctx, peerName)
        try {
            val ok = withTimeoutOrNull(120_000) { p.answer.await() } ?: false
            if (ok) {
                // shortcut: the core has no "paired" event, so re-read the list once pairing likely finished.
                Ferry.scope.launch {
                    delay(2_000)
                    Ferry.refreshPeers()
                }
            }
            return ok
        } finally {
            Ferry.prompt.compareAndSet(p, null)
            Notifs.cancel(ctx, Notifs.ID_PAIR)
        }
    }
}
