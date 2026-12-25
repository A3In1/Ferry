package dev.ferry.android

import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.bluetooth.BluetoothAdapter
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.ConnectivityManager
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.os.BatteryManager
import android.os.Build
import android.os.IBinder
import android.provider.Settings
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import dev.ferry.android.screen.Fsp
import dev.ferry.android.screen.Screen
import dev.ferry.core.FerryNode
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiRoute
import dev.ferry.core.FfiPeer
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.getAndUpdate
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.io.File

/**
 * Owns the one [FerryNode] while it runs: start → USB bridge + NSD presence + Bluetooth scan →
 * ongoing notification. Started from a visible activity, or from a Bluetooth scan hit in the
 * background (Android 12+ allows that only with a CDM association, see [Cdm]).
 */
class FerryService : Service() {
    private var job: Job? = null
    private var presence: NsdPresence? = null
    private var notification: Notification? = null
    private var battery: FfiEvent.Battery? = null

    private val batteryChanged = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context, i: Intent) {
            val level = i.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
            val scale = i.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
            if (level < 0 || scale <= 0) return
            val status = i.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
            val charging = status == BatteryManager.BATTERY_STATUS_CHARGING || status == BatteryManager.BATTERY_STATUS_FULL
            val now = FfiEvent.Battery((level * 100 / scale).toUInt(), charging)
            if (now != battery) {
                battery = now
                sendBattery()
            }
        }
    }

    private var checkIn: Job? = null
    private var presenceNet: Network? = null // the network [presence] last searched on; main only

    /** Turning Bluetooth off drops our PendingIntent scan: re-register when it's back on. */
    private val bluetoothChanged = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context, i: Intent) {
            if (i.getIntExtra(BluetoothAdapter.EXTRA_STATE, -1) != BluetoothAdapter.STATE_ON) return
            Ble.adapterReset()
            Ble.sync(ctx)
        }
    }

    /** Joined Wi-Fi or got a new address: tell each Mac where we are now, so it can reach us
     * without the cable (networks that block mDNS give it no other way to find out). */
    private val networkChanged = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = scheduleCheckIn()
        override fun onLost(network: Network) {
            Ble.linkLost()
            scheduleCheckIn()
        }
        override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) = scheduleCheckIn()
    }

    private fun scheduleCheckIn() {
        checkIn?.cancel()
        checkIn = Ferry.scope.launch {
            delay(3_000) // let addresses settle; collapses bursts of callbacks
            val node = Ferry.node.value ?: return@launch
            val cm = getSystemService(ConnectivityManager::class.java)
            // Computers found on the old network aren't "on the same Wi-Fi" any more: forget them, search here.
            withContext(Dispatchers.Main) {
                val net = cm.activeNetwork
                if (net != presenceNet) {
                    presenceNet = net
                    readvertise()
                }
            }
            val onWifi = cm.getNetworkCapabilities(cm.activeNetwork)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
            // The core updates each Mac in place where it can (same connection, new LinkInfo) and
            // re-handshakes with the rest, so every Mac learns our new addresses (T6).
            catching { node.networkChanged(Net.linkInfo(this@FerryService)) }.onFailure { Log.w(TAG, "network change: ${it.message}") }
            Ferry.peers.value.forEach { p ->
                if (onWifi && Ferry.ble.value == p.id) return@forEach Ble.tryWifi(this@FerryService, node, p.id)
                catching { node.sendEvent(p.id, FfiEvent.PhoneRunning(true)) }.onFailure { Log.w(TAG, "check-in with ${p.name}: ${it.message}") }
            }
        }
    }

    private fun sendBattery() {
        val b = battery
        if (b != null && Grant.BATTERY in Grants) Outbox.broadcast(b)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        instance = this
        goForeground(ongoing("Starting Ferry…", ""))
        // System broadcast: NOT_EXPORTED is fine (and required for runtime receivers on 34+).
        ContextCompat.registerReceiver(this, batteryChanged, IntentFilter(Intent.ACTION_BATTERY_CHANGED), ContextCompat.RECEIVER_NOT_EXPORTED)
        ContextCompat.registerReceiver(this, bluetoothChanged, IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED), ContextCompat.RECEIVER_NOT_EXPORTED)
        ContextCompat.registerReceiver(this, Dnd.changed, IntentFilter(NotificationManager.ACTION_INTERRUPTION_FILTER_CHANGED), ContextCompat.RECEIVER_NOT_EXPORTED)
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(networkChanged)
        Calls.sync(this)
        SmsReads.start(this)
        // Main thread: startup bookkeeping can't interleave with onDestroy. Nothing here blocks.
        job = Ferry.scope.launch(Dispatchers.Main) { run() }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            tellMacsAndStop()
        } else {
            // Every startForegroundService() call must be answered with startForeground().
            notification?.let(::goForeground)
        }
        // Not sticky: a killed process stays stopped until the app is opened again or (with a
        // CDM association) a Bluetooth scan hit restarts it.
        return START_NOT_STICKY
    }

    /** Tells each Mac first, while every link is still up, so it stops showing this phone as connected. Stop can't wait long. */
    private fun tellMacsAndStop() {
        Ferry.scope.launch {
            val node = Ferry.node.value
            if (node != null) withTimeoutOrNull(2_000) {
                Ferry.peers.value.forEach { p -> launch { catching { node.sendEvent(p.id, FfiEvent.PhoneRunning(false)) } } }
            }
            stopSelf()
        }
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        Screen.stop(Fsp.END_STOPPED, "Ferry stopped on the phone")
        job?.cancel()
        unregisterReceiver(batteryChanged)
        unregisterReceiver(bluetoothChanged)
        unregisterReceiver(Dnd.changed)
        Calls.stop(this)
        SmsReads.stop(this)
        // Only Stop ends the service, and Stop means stop: no Bluetooth wake-ups until the app is opened again.
        Ble.stopScan(this)
        Ble.stopBridge()
        runCatching { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(networkChanged) }
        checkIn?.cancel()
        Ringer.stop(this)
        presence?.stop()
        presence = null
        Ferry.usbListening.value = false
        Ferry.nearby.value = emptySet()
        Ferry.usb.value = emptySet()
        Ferry.internet.value = emptySet()
        Transfers.clear(this)
        Ferry.status.value = STOPPED
        Ferry.node.getAndUpdate { null }?.let { node ->
            Ferry.shutdownJob = Ferry.scope.launch { node.use { it.shutdown() } }
        }
        super.onDestroy()
    }

    /** Re-advertise presence with the node's current key (after a forget, S6). Main thread. */
    fun readvertise() {
        val node = Ferry.node.value ?: return
        presence?.stop()
        presence = if (Lan.allowed(this)) NsdPresence(this, node).also { it.start(Ferry.scope) } else null
    }

    private suspend fun run() {
        Ferry.shutdownJob?.join()
        Ferry.status.value = STARTING
        val data = File(filesDir, "ferry").apply { mkdirs() }
        val incoming = Ferry.incomingDir(this).apply { mkdirs() }
        // Keys in Android Keystore (S3); the first start moves the old key files there.
        val node = catching { FerryNode.start(data.path, deviceName(), incoming.path, Bridge(applicationContext), Keys.store(applicationContext)) }.getOrElse { e ->
            Log.e(TAG, "node start failed", e)
            Ferry.status.value = FAILED + "Close Ferry and open it again. If it keeps happening, restart the phone. (${e.text().removePrefix("reason=")})"
            return
        }
        // P5: before any session starts, so every session offers the direct Wi-Fi link
        node.setDirectLink(DirectRadios(applicationContext))
        node.setLink(Net.linkInfo(applicationContext))
        Ferry.node.value = node
        Ferry.status.value = RUNNING
        Ferry.refreshPeers()
        RemoteAccess.apply(applicationContext) // P10: off unless Remote phone is on
        PhoneCamera.apply(applicationContext) // P11: off unless Camera is on
        PhoneAudio.apply(applicationContext) // off unless Sound is on
        Nearby.init(applicationContext) // P13.3: asks about every offer from devices that aren't paired
        // Android 17 with local network refused: no mDNS (USB, Bluetooth and the device picker still work)
        if (Lan.allowed(this)) presence = NsdPresence(this, node).also { it.start(Ferry.scope) }
        catching { node.usbServe() }
            .onSuccess { Ferry.usbListening.value = true }
            .onFailure { Log.w(TAG, "USB bridge unavailable", it) } // Wi-Fi still works without it.
        // Re-send now and then so a Mac that just connected learns the level.
        coroutineScope {
            // A Mac may be showing "stopped" and may take a moment to reach. It also dropped the battery and media lines.
            node.peers().forEach { p ->
                launch {
                    repeat(12) {
                        if (catching { node.sendEvent(p.id, FfiEvent.PhoneRunning(true)) }.isSuccess) {
                            sendBattery()
                            FerryListener.instance?.refreshMedia()
                            return@launch
                        }
                        delay(5_000)
                    }
                }
            }
            launch {
                while (true) {
                    delay(5 * 60_000)
                    sendBattery()
                }
            }
            // The core has no link events; a cheap poll keeps "Connected over…" honest. Off the
            // main thread (these are blocking core calls).
            launch(Dispatchers.Default) {
                while (true) {
                    // Bluetooth bridges are listed too ("ble:…"); they're Ferry.ble, not USB.
                    val now = catching { node.usbLinks().filterNot { it.serial.startsWith("ble:") }.map { it.peerId }.toSet() }.getOrDefault(emptySet())
                    if (!now.containsAll(Ferry.usb.value)) { // unplugged
                        Ble.linkLost()
                        scheduleCheckIn()
                    }
                    Ferry.usb.value = now
                    Ferry.internet.value = catching { node.peers().map { it.id }.filter { node.route(it) == FfiRoute.INTERNET }.toSet() }.getOrDefault(emptySet())
                    delay(3_000)
                }
            }
            showStatus()
        }
    }

    private suspend fun showStatus() {
        combine(Ferry.peers, Ferry.nearby, Grants.on, Ferry.ble, combine(Ferry.usb, Ferry.internet, ::Pair)) { peers, near, grants, ble, (usb, internet) ->
            Shown(peers, peers.associate { it.name to Ferry.links(it.id, near, usb, ble, internet) }.filterValues { it.isNotEmpty() }, grants)
        }
            .distinctUntilChanged()
            .collect { (peers, linked, grants) ->
                Ble.sync(this@FerryService) // pairing or forgetting the last Mac starts/stops the presence scan
                val via = joinAnd(linked.values.flatten().distinct())
                val n = when {
                    linked.isNotEmpty() -> ongoing("Connected to ${joinAnd(linked.keys.toList())}", "Over $via", grants)
                    peers.isEmpty() -> ongoing("No computer paired yet", "Open Ferry to pair with your computer", grants)
                    else -> ongoing("Waiting for your computer", "Connects over the same Wi-Fi, a USB cable or Bluetooth", grants)
                }
                Notifs.post(this, Notifs.ID_ONGOING, n)
                Outbox.retryNow() // a Mac may have appeared: what it missed goes now
                sendBattery() // a Mac appeared or the grant changed: tell it now, not in 5 min
            }
    }

    private data class Shown(val peers: List<FfiPeer>, val linked: Map<String, List<String>>, val grants: Set<Grant>)

    private fun goForeground(n: Notification) {
        notification = n
        ServiceCompat.startForeground(this, Notifs.ID_ONGOING, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
    }

    /** The visible indicator of what's shared: the active grants are always listed here. */
    private fun ongoing(title: String, text: String, grants: Set<Grant> = Grants.on.value): Notification {
        val stop = PendingIntent.getService(this, 0, Intent(this, FerryService::class.java).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE)
        val sharing = if (grants.isEmpty()) "Nothing shared" else "Sharing " + grants.sorted().joinToString { it.short }
        return Notifs.builder(this, Notifs.CH_SERVICE, title)
            .setContentText(if (text.isEmpty()) sharing else "$text · $sharing")
            .setStyle(NotificationCompat.BigTextStyle().bigText(listOf(text, sharing).filter { it.isNotEmpty() }.joinToString("\n")))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setContentIntent(Notifs.openApp(this))
            .addAction(0, "Stop Ferry", stop)
            .apply { if (Grant.CLIPBOARD in grants) addAction(0, "Send clipboard", Clip.pendingIntent(this@FerryService)) }
            .build()
            .also { notification = it }
    }

    private fun deviceName(): String =
        Settings.Global.getString(contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() } ?: Build.MODEL

    companion object {
        private const val ACTION_STOP = "dev.ferry.android.STOP"

        @Volatile var instance: FerryService? = null

        // Ferry.status values the UI tells apart.
        const val STARTING = "Starting…"
        const val RUNNING = "Running"
        const val STOPPED = "Stopped"
        const val FAILED = "Couldn't start: "

        fun start(ctx: Context) = ContextCompat.startForegroundService(ctx, Intent(ctx, FerryService::class.java))

        fun stop(ctx: Context) = ctx.startService(Intent(ctx, FerryService::class.java).setAction(ACTION_STOP))
    }
}
