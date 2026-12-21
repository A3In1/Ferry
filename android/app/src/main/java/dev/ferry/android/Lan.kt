package dev.ferry.android

import android.annotation.SuppressLint
import android.content.Context
import android.net.nsd.DiscoveryRequest
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.util.Log
import androidx.annotation.ChecksSdkIntAtLeast
import androidx.annotation.RequiresApi
import dev.ferry.core.FfiTxt
import java.net.Inet6Address

/**
 * Android 17's local network permission (P4.1, T24, T26b). With target 37, any traffic to the
 * LAN (mDNS, the QUIC session to the Mac over Wi-Fi) needs ACCESS_LOCAL_NETWORK. It's in the
 * Nearby devices group with Bluetooth, so Ferry asks for both at once and the person sees one
 * question. USB (loopback) and the Bluetooth bridge don't need it.
 *
 * If it's refused, the system picker still works: Android shows the `_ferry._udp` devices it
 * finds, and connections to the one the person picks are allowed without the permission.
 */
object Lan {
    @SuppressLint("InlinedApi")
    const val PERMISSION = "android.permission.ACCESS_LOCAL_NETWORK"

    @get:ChecksSdkIntAtLeast(api = 37)
    val needed get() = Build.VERSION.SDK_INT >= 37

    fun allowed(ctx: Context) = !needed || ctx.granted(PERMISSION)

    /** One Nearby devices request: Bluetooth (31+), Nearby Wi-Fi for the direct link (33+) and local network (37+). */
    fun nearbyPermissions(): Array<String> =
        ((if (Ble.supported) Ble.PERMISSIONS.toList() else emptyList()) +
            (if (Build.VERSION.SDK_INT >= 33) listOf(Direct.PERMISSION) else emptyList()) +
            (if (needed) listOf(PERMISSION) else emptyList())).toTypedArray()

    /**
     * Shows Android's device picker for Ferry devices on this Wi-Fi. [onPicked] gets the TXT
     * record and "ip:port" addresses of the device the person chose (main thread). Returns a
     * function that stops listening.
     */
    @RequiresApi(37)
    fun pick(ctx: Context, onPicked: (txt: List<FfiTxt>, addrs: List<String>) -> Unit): () -> Unit {
        val nsd = ctx.getSystemService(NsdManager::class.java)
        val request = DiscoveryRequest.Builder("_ferry._udp")
            .setFlags(DiscoveryRequest.FLAG_SHOW_PICKER)
            .build()
        val cb = object : NsdManager.ServiceInfoCallback {
            override fun onServiceInfoCallbackRegistrationFailed(err: Int) { Log.w(TAG, "device picker failed: $err") }
            override fun onServiceUpdated(info: NsdServiceInfo) {
                val txt = info.attributes.map { (k, v) -> FfiTxt(k, v?.decodeToString() ?: "") }
                val addrs = info.hostAddresses.mapNotNull { a ->
                    a.hostAddress?.let { Tickets.hostPort(it, (a as? Inet6Address)?.scopeId ?: 0, info.port) }
                }
                if (addrs.isNotEmpty()) onPicked(txt, addrs)
            }
            override fun onServiceLost() {}
            override fun onServiceInfoCallbackUnregistered() {}
        }
        nsd.registerServiceInfoCallback(request, ctx.mainExecutor, cb)
        return { runCatching { nsd.unregisterServiceInfoCallback(cb) } }
    }
}
