package dev.ferry.android

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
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
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ferry.core.FfiPairingDevice
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File

/**
 * P13.3, sharing with anyone nearby: sends files to a device this phone isn't paired with, while
 * that device receives from anyone. This phone only sends; computers can receive.
 */
object Nearby {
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

/** "Share with anyone nearby" on the main screen. */
@Composable
fun NearbySection() {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    var picked by remember { mutableStateOf<List<Uri>?>(null) }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) picked = uris
    }
    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("Send files to a computer that isn't paired, while it's receiving from anyone in Ferry.", style = MaterialTheme.typography.bodyMedium)
        TextButton(onClick = { pick.launch(arrayOf("*/*")) }) { Text("Send to someone nearby…") }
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
