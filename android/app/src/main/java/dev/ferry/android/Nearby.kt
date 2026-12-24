package dev.ferry.android

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.net.Uri
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.provider.OpenableColumns
import android.util.Log
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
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
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.app.NotificationCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import dev.ferry.core.FfiDropHandler
import dev.ferry.core.FfiDropWindow
import dev.ferry.core.FfiPairingDevice
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger

/**
 * P13.3, sharing with anyone nearby: for 10 minutes this phone takes files from devices it
 * isn't paired with (Ferry apps nearby list it; a browser uses the share page at its link), and
 * every offer is asked about in a notification before a byte is saved. Received files go to
 * Downloads/Ferry like any other. Sending: pick files, then a device that's receiving now.
 */
object Nearby : FfiDropHandler {
    private const val TAG = "FerryNearby"
    private const val ASK_BASE = 4200
    const val EXTRA_ID = "id"
    const val EXTRA_YES = "yes"

    val window = MutableStateFlow<FfiDropWindow?>(null)
    private val asks = ConcurrentHashMap<Int, CompletableDeferred<Boolean>>()
    private val next = AtomicInteger(0)
    private var app: Context? = null
    private var reg: NsdManager.RegistrationListener? = null

    /** At node start. */
    fun init(ctx: Context) {
        app = ctx.applicationContext
        Ferry.node.value?.setDropHandler(this)
    }

    suspend fun open(ctx: Context) {
        val node = Ferry.awaitNode() ?: return Ferry.toast(ctx, Ferry.NOT_RUNNING)
        try {
            window.value = node.openDrop()
            advertise(ctx)
        } catch (e: Exception) {
            Ferry.toast(ctx, "Couldn't start receiving: ${e.friendly()}")
        }
    }

    fun close(ctx: Context) {
        Ferry.node.value?.closeDrop()
        unadvertise(ctx)
        window.value = null
    }

    /** The pairing-mode record with `r=1`, so Ferry nearby lists this phone while it's open. */
    private fun advertise(ctx: Context) {
        val node = Ferry.node.value ?: return
        unadvertise(ctx)
        val info = NsdServiceInfo().apply {
            serviceName = node.deviceName().take(60)
            serviceType = "_ferry._udp"
            port = node.port().toInt()
            node.pairingTxt().forEach { setAttribute(it.key, it.value) }
        }
        val l = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(info: NsdServiceInfo) {}
            override fun onRegistrationFailed(info: NsdServiceInfo, err: Int) { Log.w(TAG, "advert failed: $err") }
            override fun onServiceUnregistered(info: NsdServiceInfo) {}
            override fun onUnregistrationFailed(info: NsdServiceInfo, err: Int) {}
        }
        reg = l
        runCatching { ctx.getSystemService(NsdManager::class.java).registerService(info, NsdManager.PROTOCOL_DNS_SD, l) }
            .onFailure { Log.w(TAG, "advert: $it") }
    }

    private fun unadvertise(ctx: Context) {
        reg?.let { l -> runCatching { ctx.getSystemService(NsdManager::class.java).unregisterService(l) } }
        reg = null
    }

    /** From the core: a notification with Accept and Decline; no answer in time = no. */
    override suspend fun ask(from: String, browser: Boolean, names: List<String>, totalBytes: ULong): Boolean {
        val c = app ?: return false
        val id = ASK_BASE + (next.getAndIncrement() and 0xff)
        val answer = CompletableDeferred<Boolean>()
        asks[id] = answer
        val what = if (names.size == 1) "“${names[0]}” (${size(totalBytes.toLong())})" else "${names.size} files (${size(totalBytes.toLong())})"
        val how = if (browser) "a web browser on your network" else "Ferry on a device nearby that isn't paired"
        fun action(yes: Boolean) = PendingIntent.getBroadcast(
            c, id * 2 + if (yes) 1 else 0,
            Intent(c, DropAnswer::class.java).putExtra(EXTRA_ID, id).putExtra(EXTRA_YES, yes),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val n = NotificationCompat.Builder(c, Notifs.CH_PAIR)
            .setSmallIcon(R.drawable.ic_ferry)
            .setContentTitle("$from wants to send you $what")
            .setStyle(NotificationCompat.BigTextStyle().bigText(
                "It comes from $how. The name is what they typed, so only accept if you expect it."))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setOngoing(true)
            .addAction(0, "Decline", action(false))
            .addAction(0, "Accept", action(true))
            .build()
        val nm = c.getSystemService(NotificationManager::class.java)
        runCatching { nm.notify(id, n) }
        val yes = withTimeoutOrNull(115_000) { answer.await() } ?: false
        asks.remove(id)
        nm.cancel(id)
        return yes
    }

    fun answer(id: Int, yes: Boolean) {
        asks.remove(id)?.complete(yes)
    }

    override fun onSaved(from: String, path: String) {
        val c = app ?: return
        Transfers.saveToDownloads(c, "drop:$path", File(path))
    }

    override fun onFailed(from: String, error: String) {
        val c = app ?: return
        Notifs.result(c, "A file from $from didn't arrive", error, from.hashCode())
    }

    override fun onClosed() {
        app?.let { unadvertise(it) }
        window.value = null
    }

    fun size(bytes: Long): String = android.text.format.Formatter.formatShortFileSize(app ?: return "$bytes bytes", bytes)

    /** Copies the picked files into cache (the core sends from paths), sends, then deletes the copies. */
    suspend fun send(ctx: Context, to: FfiPairingDevice, uris: List<Uri>) {
        val node = Ferry.awaitNode() ?: return Ferry.toast(ctx, Ferry.NOT_RUNNING)
        val dir = File(ctx.cacheDir, "drop-out/${System.nanoTime()}").apply { mkdirs() }
        try {
            val paths = withContext(Dispatchers.IO) {
                uris.mapIndexedNotNull { i, u ->
                    val name = ctx.contentResolver.query(u, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                        ?.use { c -> if (c.moveToFirst()) c.getString(0) else null } ?: "file-$i"
                    val f = File(File(dir, "$i").apply { mkdirs() }, name.replace('/', '_'))
                    runCatching { ctx.contentResolver.openInputStream(u)?.use { inp -> f.outputStream().use { inp.copyTo(it, 1 shl 20) } } }
                        .getOrNull()?.let { f.path }
                }
            }
            if (paths.isEmpty()) return Ferry.toast(ctx, "Couldn't open the selected files. Try picking them again.")
            Ferry.toast(ctx, "Waiting for ${to.name} to accept…")
            val saved = node.sendDrop(to.id, to.addrs, paths)
            Ferry.toast(ctx, "${to.name} accepted and saved ${if (saved.size == 1) saved[0] else "${saved.size} files"}")
        } catch (e: Exception) {
            Ferry.toast(ctx, "${to.name} didn't get the files: ${e.friendly()}")
        } finally {
            dir.deleteRecursively()
        }
    }
}

/** Accept or Decline on an offer's notification. Not exported: only this app's own intents. */
class DropAnswer : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        Nearby.answer(intent.getIntExtra(Nearby.EXTRA_ID, -1), intent.getBooleanExtra(Nearby.EXTRA_YES, false))
    }
}

fun qrBitmap(text: String, size: Int = 512): Bitmap {
    val m = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, size, size)
    val px = IntArray(size * size) { i -> if (m[i % size, i / size]) 0xFF000000.toInt() else 0xFFFFFFFF.toInt() }
    return Bitmap.createBitmap(px, size, size, Bitmap.Config.ARGB_8888)
}

/** "Share with anyone nearby" on the main screen. */
@Composable
fun NearbySection() {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val w by Nearby.window.collectAsStateWithLifecycle()
    var picked by remember { mutableStateOf<List<Uri>?>(null) }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) picked = uris
    }
    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        val open = w
        if (open == null) {
            Text("For devices that aren't paired. You're asked about every file sent to you.", style = MaterialTheme.typography.bodyMedium)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(onClick = { scope.launch { Nearby.open(ctx) } }) { Text("Receive for 10 minutes") }
                TextButton(onClick = { pick.launch(arrayOf("*/*")) }) { Text("Send to someone nearby…") }
            }
        } else {
            val minutes = ((open.untilUnixMs.toLong() - System.currentTimeMillis()) / 60000).coerceAtLeast(0)
            Text("Receiving from anyone for $minutes more minutes. Ferry nearby lists this phone; a phone or computer without Ferry can scan this code on the same Wi-Fi.",
                style = MaterialTheme.typography.bodyMedium)
            open.urls.firstOrNull()?.let { link ->
                val bmp = remember(link) { qrBitmap(link).asImageBitmap() }
                Image(bmp, contentDescription = "QR code for the share page", modifier = Modifier.size(200.dp).align(Alignment.CenterHorizontally))
                Text(link, style = MaterialTheme.typography.bodySmall)
            }
            Text("The page is plain HTTP on your Wi-Fi: someone who can watch its traffic could see what is sent.",
                style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                TextButton(onClick = { Nearby.close(ctx) }) { Text("Stop receiving") }
                TextButton(onClick = { pick.launch(arrayOf("*/*")) }) { Text("Send to someone nearby…") }
            }
        }
    }
    picked?.let { uris -> DropTargetDialog(uris.size, onDismiss = { picked = null }) { d -> picked = null; scope.launch { Nearby.send(ctx, d, uris) } } }
}

/** Devices nearby receiving from anyone (mDNS `r=1`), while the dialog is open. */
@Composable
fun DropTargetDialog(files: Int, onDismiss: () -> Unit, onPick: (FfiPairingDevice) -> Unit) {
    val ctx = LocalContext.current
    val node by Ferry.node.collectAsStateWithLifecycle()
    val n = node
    val browse = remember(n) { n?.takeIf { Lan.allowed(ctx) }?.let { PairingBrowse(ctx, it) { txt -> it.parseDropTxt(txt) } } }
    DisposableEffect(browse) {
        browse?.start()
        onDispose { browse?.stop() }
    }
    val none = remember { MutableStateFlow<List<FfiPairingDevice>>(emptyList()) }
    val found by (browse?.found ?: none).collectAsStateWithLifecycle()
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Send ${count(files, "file")} to") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (found.isEmpty()) Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                    Text("Looking on this Wi-Fi… On the other device, turn on Receive from anyone in Ferry.")
                }
                found.forEach { d -> TextButton(onClick = { onPick(d) }, modifier = Modifier.fillMaxWidth()) { Text(d.name) } }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
