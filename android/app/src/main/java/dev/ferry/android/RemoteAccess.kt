package dev.ferry.android

import android.app.NotificationManager
import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.util.Log
import androidx.core.app.NotificationCompat
import java.net.NetworkInterface

/**
 * P10.1, phone side: with Remote phone on, paired computers reach this phone's adb daemon through
 * the Ferry session. Ferry finds the wireless debugging port (adbd advertises it on the network
 * as `_adb-tls-connect._tcp`) and hands it to the core; adb's own key check still decides who may
 * connect. While a computer is connected, an ongoing notification says so.
 */
object RemoteAccess {
    private const val TAG = "FerryRemote"
    private const val TYPE = "_adb-tls-connect._tcp."
    private const val NOTIF_ID = 410
    @Volatile private var port = 0
    private var discovery: NsdManager.DiscoveryListener? = null

    /** Called when the grant or the paired devices change, and when the node starts. */
    fun apply(ctx: Context) {
        val node = Ferry.node.value ?: return
        val on = Grant.REMOTE in Grants
        node.setRemotePhonePeers(if (on) Ferry.peers.value.map { it.id } else emptyList())
        if (on) find(ctx.applicationContext) else stop(ctx.applicationContext)
        node.setAdbTarget(if (on) port.toUShort() else 0u)
    }

    private fun ownAddresses(): Set<String> = runCatching {
        NetworkInterface.getNetworkInterfaces().toList().flatMap { i -> i.inetAddresses.toList() }
            .mapNotNull { it.hostAddress?.substringBefore('%') }.toSet()
    }.getOrDefault(emptySet())

    /** Looks for this phone's own wireless debugging service (it is on only while turned on). */
    private fun find(ctx: Context) {
        if (discovery != null) return
        val nsd = ctx.getSystemService(NsdManager::class.java)
        val l = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(serviceType: String) {}
            override fun onDiscoveryStopped(serviceType: String) {}
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) { discovery = null }
            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
            override fun onServiceLost(service: NsdServiceInfo) {}
            override fun onServiceFound(service: NsdServiceInfo) {
                @Suppress("DEPRECATION")
                nsd.resolveService(service, object : NsdManager.ResolveListener {
                    override fun onResolveFailed(s: NsdServiceInfo, errorCode: Int) {}
                    override fun onServiceResolved(s: NsdServiceInfo) {
                        @Suppress("DEPRECATION")
                        val host = s.host?.hostAddress?.substringBefore('%') ?: return
                        if (host !in ownAddresses()) return // another phone's
                        port = s.port
                        Log.w(TAG, "wireless debugging found on this phone")
                        Ferry.node.value?.takeIf { Grant.REMOTE in Grants }?.setAdbTarget(port.toUShort())
                    }
                })
            }
        }
        discovery = l
        runCatching { nsd.discoverServices(TYPE, NsdManager.PROTOCOL_DNS_SD, l) }.onFailure { discovery = null }
    }

    private fun stop(ctx: Context) {
        val l = discovery ?: return
        discovery = null
        runCatching { ctx.getSystemService(NsdManager::class.java).stopServiceDiscovery(l) }
    }

    /** The indicator: shown while a computer is connected to this phone remotely. */
    fun indicator(ctx: Context, computer: String, active: Boolean) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        if (!active) return nm.cancel(NOTIF_ID)
        val n = NotificationCompat.Builder(ctx, Notifs.CH_ASK)
            .setSmallIcon(R.drawable.ic_ferry)
            .setContentTitle("$computer is using this phone")
            .setContentText("Remote phone is on. Turn off wireless debugging or Remote phone in Ferry to end it.")
            .setOngoing(true)
            .setContentIntent(Notifs.openApp(ctx))
            .build()
        runCatching { nm.notify(NOTIF_ID, n) }
    }
}
