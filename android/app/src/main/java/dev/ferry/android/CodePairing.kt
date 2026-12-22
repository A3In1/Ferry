package dev.ferry.android

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.util.Log
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ferry.core.FerryException
import dev.ferry.core.FerryNode
import dev.ferry.core.FfiPairingDevice
import dev.ferry.core.FfiTxt
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import java.net.Inet6Address

/**
 * Lists devices showing a typed pairing code (mDNS TXT `p=1`, T16) while the "Type a code"
 * dialog is open. Holds the multicast lock only that long.
 */
class PairingBrowse(
    ctx: Context,
    private val node: FerryNode,
    /** Which records to list: pairing mode by default; P13.3 passes `parseDropTxt`. */
    private val parse: (List<FfiTxt>) -> FfiPairingDevice? = { node.parsePairingTxt(it) },
) {
    private val nsd = ctx.getSystemService(NsdManager::class.java)
    private val multicast = ctx.applicationContext.getSystemService(WifiManager::class.java)
        .createMulticastLock("ferry-pairing").apply { setReferenceCounted(false) }
    val found = MutableStateFlow<List<FfiPairingDevice>>(emptyList())
    private var listener: NsdManager.DiscoveryListener? = null

    fun start() {
        multicast.acquire()
        val l = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(type: String) {}
            override fun onDiscoveryStopped(type: String) {}
            override fun onStartDiscoveryFailed(type: String, err: Int) { Log.w(TAG, "pairing discovery failed: $err") }
            override fun onStopDiscoveryFailed(type: String, err: Int) {}
            override fun onServiceFound(info: NsdServiceInfo) = resolve(info)
            override fun onServiceLost(info: NsdServiceInfo) {}
        }
        listener = l
        nsd.discoverServices("_ferry._udp", NsdManager.PROTOCOL_DNS_SD, l)
    }

    fun stop() {
        listener?.let { runCatching { nsd.stopServiceDiscovery(it) } }
        listener = null
        if (multicast.isHeld) multicast.release()
    }

    @Suppress("DEPRECATION") // resolveService: fine for a short-lived list
    private fun resolve(info: NsdServiceInfo) {
        nsd.resolveService(
            info,
            object : NsdManager.ResolveListener {
                override fun onResolveFailed(info: NsdServiceInfo, err: Int) {}
                override fun onServiceResolved(info: NsdServiceInfo) {
                    val txt = info.attributes.map { (k, v) -> FfiTxt(k, v?.decodeToString() ?: "") }
                    val dev = parse(txt) ?: return
                    val hosts = if (Build.VERSION.SDK_INT >= 34) info.hostAddresses else listOfNotNull(info.host)
                    val addrs = hosts.mapNotNull { a ->
                        a.hostAddress?.let { Tickets.hostPort(it, (a as? Inet6Address)?.scopeId ?: 0, info.port) }
                    }
                    found.update { list -> (list.filter { it.id != dev.id } + dev.copy(addrs = addrs)).sortedBy { it.name } }
                }
            },
        )
    }
}

/** Typed-code pairing (T16): pick a device showing a code, type its 8 digits. */
@Composable
fun TypeCodeDialog(onDismiss: () -> Unit) {
    val ctx = LocalContext.current
    val node by Ferry.node.collectAsStateWithLifecycle()
    val n = node
    // Android 17 without local network access: no browsing; the person picks from Android's list.
    val lan = Lan.allowed(ctx)
    val browse = remember(n) { n?.takeIf { lan }?.let { PairingBrowse(ctx, it) } }
    var pickedDev by remember { mutableStateOf<FfiPairingDevice?>(null) }
    DisposableEffect(browse) {
        browse?.start()
        onDispose { browse?.stop() }
    }
    val none = remember { MutableStateFlow<List<FfiPairingDevice>>(emptyList()) }
    val browsed by (browse?.found ?: none).collectAsStateWithLifecycle()
    val devices = pickedDev?.let { listOf(it) } ?: browsed
    var picked by remember { mutableStateOf<String?>(null) }
    var text by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val scope = rememberCoroutineScope()
    val target = devices.firstOrNull { it.id == picked } ?: devices.singleOrNull()
    val code = Tickets.code(text)
    val err = error
    AlertDialog(
        onDismissRequest = { if (!busy) onDismiss() },
        title = { Text("Type a pairing code") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("On the other device, choose Show a Code. It shows 8 digits.")
                when {
                    devices.isEmpty() && !lan && Build.VERSION.SDK_INT >= 37 -> TextButton(onClick = {
                        var stop: (() -> Unit)? = null
                        stop = Lan.pick(ctx) { txt, addrs ->
                            val d = n?.parsePairingTxt(txt) ?: return@pick
                            stop?.invoke()
                            pickedDev = d.copy(addrs = addrs)
                        }
                    }) { Text("Pick the device from Android's list") }
                    devices.isEmpty() -> Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                        Text("Looking for devices showing a code on this Wi-Fi…")
                    }
                    devices.size > 1 -> devices.forEach { d ->
                        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
                            RadioButton(selected = target?.id == d.id, onClick = { picked = d.id })
                            Text(d.name)
                        }
                    }
                    else -> Text("Pairing with ${devices[0].name}")
                }
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it.take(12); error = null },
                    label = { Text("Code") },
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                    isError = err != null,
                    supportingText = if (err != null) ({ Text(err) }) else null,
                    singleLine = true,
                    enabled = !busy,
                )
            }
        },
        confirmButton = {
            TextButton(
                enabled = !busy && code != null && target != null,
                onClick = {
                    val t = target ?: return@TextButton
                    val c = code ?: return@TextButton
                    val nd = n ?: return@TextButton
                    busy = true
                    scope.launch {
                        catching { nd.pairWithCode(t.id, t.addrs, c) }
                            .onSuccess {
                                Ferry.refreshPeers()
                                Ferry.toast(ctx, "Paired with ${it.name}")
                                onDismiss()
                            }
                            .onFailure { e ->
                                Log.w(TAG, "code pairing failed: ${e.text()}")
                                error = when (e) {
                                    is FerryException.WrongCode -> "That code is wrong. Check the digits and try again."
                                    is FerryException.CodeBurnt ->
                                        "Three wrong codes were typed, so that code stopped working. If they weren't all yours, someone nearby tried to pair. Show a new code on ${t.name}."
                                    else -> e.friendly()
                                }
                                text = ""
                            }
                        busy = false
                    }
                },
            ) { Text("Pair") }
        },
        dismissButton = { TextButton(onClick = onDismiss, enabled = !busy) { Text("Cancel") } },
    )
}
