package dev.ferry.android

import android.bluetooth.BluetoothManager
import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.wifi.WifiInfo
import dev.ferry.core.FfiLinkInfo

/** This phone's links for the core's LinkInfo (sent to paired devices on every network change, P1). */
object Net {
    /** Wi-Fi band name the core understands, from the channel frequency in MHz. */
    fun band(freqMhz: Int): String? = when (freqMhz) {
        in 2400..2500 -> "wifi_2g"
        in 4900..5900 -> "wifi_5g"
        in 5925..7125 -> "wifi_6g"
        else -> null
    }

    /**
     * Radios in use now. No BSSID: Android only gives it with location access, which Ferry doesn't
     * ask for, so the network tag stays empty and peers just don't learn "same access point".
     */
    fun linkInfo(ctx: Context): FfiLinkInfo {
        val radios = mutableListOf<String>()
        try {
            val cm = ctx.getSystemService(ConnectivityManager::class.java)
            val caps = cm?.getNetworkCapabilities(cm.activeNetwork)
            if (caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true) {
                // transportInfo is API 29+, which is Ferry's minSdk
                (caps.transportInfo as? WifiInfo)?.frequency?.let(::band)?.let { radios += it }
            }
            if (caps?.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == true) radios += "ethernet"
            if (ctx.getSystemService(BluetoothManager::class.java)?.adapter?.isEnabled == true) radios += "bt_le"
        } catch (e: SecurityException) {
            // a radio we may not look at is simply not listed
        }
        // P5: Wi-Fi Direct (and the 16+ hotspot) for the direct link
        return FfiLinkInfo(radios = radios, bssid = null, channelsMhz = emptyList(), canHost = Direct.canHost(ctx), canJoin = Direct.canJoin(ctx))
    }
}
