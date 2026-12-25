package dev.ferry.android

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import android.content.pm.PackageManager
import android.net.wifi.SoftApConfiguration
import android.net.wifi.WifiManager
import android.net.wifi.WifiSsid
import android.net.wifi.p2p.WifiP2pConfig
import android.net.wifi.p2p.WifiP2pGroup
import android.net.wifi.p2p.WifiP2pInfo
import android.net.wifi.p2p.WifiP2pManager
import android.os.Build
import android.os.Looper
import android.util.Log
import androidx.annotation.RequiresApi
import dev.ferry.core.FerryException
import dev.ferry.core.FfiDirectLink
import dev.ferry.core.FfiHosted
import dev.ferry.core.FfiPurpose
import dev.ferry.core.FfiUpgradeOutcome
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeout
import java.net.Inet4Address
import java.net.NetworkInterface
import kotlin.coroutines.resume

/**
 * The direct Wi-Fi link's radios on Android (P5.2). The core decides who hosts and sends the
 * network name and passphrase inside the encrypted session; this hosts or joins.
 *
 * - For a computer (Mac, Windows, Linux): Android 16+ starts a local-only hotspot with Ferry's
 *   name (`DIRECT-Fy-…`) and passphrase; Android 10 to 15 starts a Wi-Fi Direct group under
 *   the same name, which a computer joins like any Wi-Fi network.
 * - For another Android phone: always a Wi-Fi Direct group, which the other phone joins as a
 *   Wi-Fi Direct client, so neither phone leaves its own Wi-Fi.
 *
 * Joining is only ever another phone's group, so it doesn't ask: the phone keeps its Wi-Fi.
 */
class DirectRadios(private val ctx: Context) : FfiDirectLink {
    private val wifi = ctx.getSystemService(WifiManager::class.java)
    private val p2p: WifiP2pManager? = ctx.getSystemService(WifiP2pManager::class.java)
    private val channel: WifiP2pManager.Channel? by lazy { p2p?.initialize(ctx, Looper.getMainLooper(), null) }

    @Volatile private var hotspot: WifiManager.LocalOnlyHotspotReservation? = null
    @Volatile private var group = false
    @Volatile private var joined = false

    override suspend fun host(ssid: String, passphrase: String, peerPlatform: String): FfiHosted {
        check(Direct.canHost(ctx)) { "Nearby devices permission is off" }
        return if (peerPlatform != "android" && Build.VERSION.SDK_INT >= 36) hotspot(ssid, passphrase) else group(ssid, passphrase, peerPlatform == "macos")
    }

    @RequiresApi(36)
    @SuppressLint("MissingPermission") // checked in host()
    private suspend fun hotspot(ssid: String, passphrase: String): FfiHosted {
        val config = SoftApConfiguration.Builder()
            .setWifiSsid(WifiSsid.fromBytes(ssid.toByteArray()))
            .setPassphrase(passphrase, SoftApConfiguration.SECURITY_TYPE_WPA2_PSK)
            .build()
        val before = ipv4s().toSet()
        val r = withTimeout(15_000) {
            suspendCancellableCoroutine<WifiManager.LocalOnlyHotspotReservation> { cont ->
                wifi.startLocalOnlyHotspotWithConfiguration(config, ctx.mainExecutor, object : WifiManager.LocalOnlyHotspotCallback() {
                    override fun onStarted(reservation: WifiManager.LocalOnlyHotspotReservation) {
                        if (cont.isActive) cont.resume(reservation) else reservation.close()
                    }
                    override fun onFailed(reason: Int) {
                        if (cont.isActive) cont.resumeWith(Result.failure(FerryException.Failed("hotspot failed ($reason)")))
                    }
                    override fun onStopped() { hotspot = null }
                })
            }
        }
        hotspot = r
        // the hotspot's interface is the one that just appeared
        val ips = waitForNewIps(before)
        Log.i(TAG, "direct link: hotspot up")
        return FfiHosted(channelMhz = 0u, ips = ips)
    }

    @SuppressLint("MissingPermission") // checked in host()
    private suspend fun group(ssid: String, passphrase: String, prefer5Ghz: Boolean): FfiHosted {
        val (m, ch) = p2pOrThrow()
        // a group left over from an earlier run would keep its old credentials
        call { l -> m.removeGroup(ch, l) }
        suspend fun create(band: Int): Int? {
            val config = WifiP2pConfig.Builder()
                .setNetworkName(ssid)
                .setPassphrase(passphrase)
                .setGroupOperatingBand(band)
                .build()
            return call { l -> m.createGroup(ch, config, l) }
        }
        // AUTO often lands on slow 2.4 GHz; every Mac has 5 GHz
        val err5 = if (prefer5Ghz) create(WifiP2pConfig.GROUP_OWNER_BAND_5GHZ) else -1
        (if (err5 == null) null else create(WifiP2pConfig.GROUP_OWNER_BAND_AUTO)).let { err -> if (err != null) throw FerryException.Failed("Wi-Fi Direct group failed ($err)") }
        group = true
        val g: WifiP2pGroup = withTimeout(15_000) {
            while (true) {
                val info = suspendCancellableCoroutine<WifiP2pGroup?> { c -> m.requestGroupInfo(ch) { c.resume(it) } }
                if (info != null && info.isGroupOwner) return@withTimeout info
                delay(300)
            }
            @Suppress("UNREACHABLE_CODE")
            error("unreachable")
        }
        val ips = g.`interface`?.let { ipv4s(it) }.orEmpty().ifEmpty { listOf(GROUP_OWNER_IP) }
        Log.i(TAG, "direct link: Wi-Fi Direct group up on ${g.frequency} MHz")
        return FfiHosted(channelMhz = g.frequency.toUInt(), ips = ips)
    }

    override fun stopHost() {
        hotspot?.close()
        hotspot = null
        if (group) {
            group = false
            val (m, ch) = p2p to channel
            if (m != null && ch != null) m.removeGroup(ch, null)
        }
    }

    // Only another phone's Wi-Fi Direct group: this phone keeps its own Wi-Fi, so no question.
    override suspend fun allowJoin(peerId: String, peerName: String, bytes: ULong, purpose: FfiPurpose) = Direct.canJoin(ctx)

    @SuppressLint("MissingPermission") // checked by allowJoin
    override suspend fun join(ssid: String, passphrase: String, channelMhz: UInt) {
        val (m, ch) = p2pOrThrow()
        val config = WifiP2pConfig.Builder()
            .setNetworkName(ssid)
            .setPassphrase(passphrase)
            .apply { if (channelMhz > 0u) setGroupOperatingFrequency(channelMhz.toInt()) }
            .build()
        call { l -> m.connect(ch, config, l) }.let { err -> if (err != null) throw FerryException.Failed("Wi-Fi Direct connect failed ($err)") }
        joined = true
        withTimeout(20_000) {
            while (true) {
                val info = suspendCancellableCoroutine<WifiP2pInfo?> { c -> m.requestConnectionInfo(ch) { c.resume(it) } }
                if (info?.groupFormed == true && !info.isGroupOwner) break
                delay(300)
            }
        }
        Log.i(TAG, "direct link: joined a Wi-Fi Direct group")
    }

    override fun leave() {
        if (!joined) return
        joined = false
        val (m, ch) = p2p to channel
        if (m != null && ch != null) {
            m.cancelConnect(ch, null)
            m.removeGroup(ch, null)
        }
    }

    private fun p2pOrThrow(): Pair<WifiP2pManager, WifiP2pManager.Channel> {
        val m = p2p ?: throw FerryException.Failed("no Wi-Fi Direct on this phone")
        val ch = channel ?: throw FerryException.Failed("Wi-Fi Direct unavailable")
        return m to ch
    }

    /** Runs a WifiP2pManager call; null on success, else the failure reason. */
    private suspend fun call(op: (WifiP2pManager.ActionListener) -> Unit): Int? = suspendCancellableCoroutine { c ->
        op(object : WifiP2pManager.ActionListener {
            override fun onSuccess() { if (c.isActive) c.resume(null) }
            override fun onFailure(reason: Int) { if (c.isActive) c.resume(reason) }
        })
    }

    private suspend fun waitForNewIps(before: Set<String>): List<String> {
        repeat(25) {
            val now = ipv4s().filter { it !in before }
            if (now.isNotEmpty()) return now
            delay(200)
        }
        return emptyList()
    }

    private companion object {
        /** Android's Wi-Fi Direct group owner address. */
        const val GROUP_OWNER_IP = "192.168.49.1"

        fun ipv4s(name: String? = null): List<String> = try {
            NetworkInterface.getNetworkInterfaces().toList()
                .filter { it.isUp && !it.isLoopback && (name == null || it.name == name) }
                .flatMap { i -> i.inetAddresses.toList().filterIsInstance<Inet4Address>().mapNotNull { it.hostAddress } }
        } catch (e: Exception) {
            emptyList()
        }
    }
}

/** Whether this phone can host or join a direct link (sent to peers in LinkInfo), and the P5.4 fallback. */
object Direct {
    /** The core asks for a direct link from this size on (ferry_core::upgrade::MIN_BYTES). */
    const val MIN_BYTES = 5L shl 20

    enum class Fallback { BLUETOOTH, SHARE, CANCEL }

    /** Bytes behind content [uris] (unknown sizes count 0). */
    fun totalSize(ctx: Context, uris: List<Uri>): Long = uris.sumOf { uri ->
        runCatching {
            ctx.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c ->
                if (c.moveToFirst() && !c.isNull(0)) c.getLong(0) else 0L
            } ?: 0L
        }.getOrDefault(0L)
    }

    /** No direct link opened: send over Bluetooth anyway, share another way, or stop. */
    suspend fun askFallback(activity: Activity, peer: String, size: String, outcome: FfiUpgradeOutcome?): Fallback =
        withContext(Dispatchers.Main) {
            suspendCancellableCoroutine { cont ->
                val why = when (outcome) {
                    FfiUpgradeOutcome.USER_DECLINED -> "$peer didn't allow a direct Wi-Fi link."
                    FfiUpgradeOutcome.PERMISSION -> "Ferry needs the Nearby devices permission for a direct Wi-Fi link."
                    else -> "A direct Wi-Fi link with $peer didn't open."
                }
                fun done(f: Fallback) { if (cont.isActive) cont.resume(f) }
                AlertDialog.Builder(activity)
                    .setTitle("Send $size over Bluetooth?")
                    .setMessage("$why Over Bluetooth this can take a long time. You can also share it another way.")
                    .setPositiveButton("Send over Bluetooth") { _, _ -> done(Fallback.BLUETOOTH) }
                    .setNeutralButton("Share another way") { _, _ -> done(Fallback.SHARE) }
                    .setNegativeButton("Cancel") { _, _ -> done(Fallback.CANCEL) }
                    .setOnCancelListener { done(Fallback.CANCEL) }
                    .show()
            }
        }

    /** The system share sheet with the same files (Quick Share and the like), without Ferry itself. */
    fun shareElsewhere(activity: Activity, uris: List<Uri>) {
        if (uris.isEmpty()) return
        val send = Intent(if (uris.size == 1) Intent.ACTION_SEND else Intent.ACTION_SEND_MULTIPLE).apply {
            type = "*/*"
            if (uris.size == 1) putExtra(Intent.EXTRA_STREAM, uris[0]) else putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
            clipData = ClipData.newRawUri(null, uris[0]).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        val chooser = Intent.createChooser(send, "Share another way")
            .putExtra(Intent.EXTRA_EXCLUDE_COMPONENTS, arrayOf(ComponentName(activity, ShareActivity::class.java)))
        runCatching { activity.startActivity(chooser) }.onFailure { Ferry.toast(activity, "Couldn't open the share sheet") }
    }

    /** Wi-Fi Direct needs Nearby Wi-Fi devices (13+) or precise location (10 to 12). */
    val PERMISSION: String
        get() = if (Build.VERSION.SDK_INT >= 33) Manifest.permission.NEARBY_WIFI_DEVICES else Manifest.permission.ACCESS_FINE_LOCATION

    private fun supported(ctx: Context) = ctx.packageManager.hasSystemFeature(PackageManager.FEATURE_WIFI_DIRECT)

    fun canHost(ctx: Context) = supported(ctx) && ctx.granted(PERMISSION)

    fun canJoin(ctx: Context) = canHost(ctx)
}
