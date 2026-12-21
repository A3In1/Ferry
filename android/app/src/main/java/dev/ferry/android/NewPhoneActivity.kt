package dev.ferry.android

import android.Manifest
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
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
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiPeer
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * P12: moving to a new phone. On the new phone: pick the old phone; Ferry then imports what it
 * sends. On the old phone: pick the new phone, tick what to move, start. During a new phone's
 * setup the official tools come first (P12.3), and this screen says so.
 */
class NewPhoneActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { FerryTheme { NewPhoneScreen(onDone = ::finish) } }
    }

    override fun onDestroy() {
        // leaving the screen ends new-phone mode on this phone
        runCatching { Ferry.node.value?.setMigrateFrom(null, null) }
        super.onDestroy()
    }
}

/** Shown on the new phone when the old phone's report arrives (set from Ferry.onEvent). */
object NewPhoneReport {
    val last = kotlinx.coroutines.flow.MutableStateFlow<FfiEvent.MigrateReport?>(null)
}

private enum class Role { NONE, NEW, OLD }

private fun mediaPermissions() = if (Build.VERSION.SDK_INT >= 33) {
    listOf(Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO)
} else {
    listOf(Manifest.permission.READ_EXTERNAL_STORAGE)
}

fun permissionsFor(newPhone: Boolean): Array<String> = (
    mediaPermissions() + listOf(Manifest.permission.READ_CONTACTS, Manifest.permission.READ_CALENDAR) +
        if (newPhone) listOf(Manifest.permission.WRITE_CONTACTS, Manifest.permission.WRITE_CALENDAR) else emptyList()
    ).toTypedArray()

@Composable
private fun NewPhoneScreen(onDone: () -> Unit) {
    val ctx = LocalContext.current
    val scope = rememberCoroutineScope()
    val peers by Ferry.peers.collectAsStateWithLifecycle()
    val phones = peers.filter { it.platform in setOf("android", "ios", "ipados", "") }
    val report by NewPhoneReport.last.collectAsStateWithLifecycle()
    var role by remember { mutableStateOf(Role.NONE) }
    var peer by remember { mutableStateOf<FfiPeer?>(null) }
    var counts by remember { mutableStateOf<List<Migrate.Count>>(emptyList()) }
    var picked by remember { mutableStateOf(Migrate.Category.entries.toSet()) }
    var progress by remember { mutableStateOf<Pair<Int, Int>?>(null) }
    var status by remember { mutableStateOf("") }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { _ ->
        if (role == Role.OLD) scope.launch { counts = withContext(Dispatchers.IO) { Migrate.inventory(ctx) } }
    }

    Scaffold { pad ->
        Column(
            Modifier.fillMaxSize().padding(pad).verticalScroll(rememberScrollState()).padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Text("Moving to a new phone", style = MaterialTheme.typography.headlineSmall)
            Text(
                "Setting up a new phone? Its own tool comes first: Transfer to Android on an iPhone, Google's cable route, " +
                    "or Move to iOS. Only they move messages, call history and app data. Afterwards, Ferry moves photos, " +
                    "videos, contacts and calendars, in either direction, and can pick up where it stopped.",
                style = MaterialTheme.typography.bodyMedium,
            )
            when (role) {
                Role.NONE -> Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button(onClick = { role = Role.NEW; ask.launch(permissionsFor(true)) }) { Text("This is the new phone") }
                    OutlinedButton(onClick = { role = Role.OLD; ask.launch(permissionsFor(false)) }) { Text("This is the old phone") }
                }
                else -> {
                    Text(if (role == Role.NEW) "Which phone is it coming from?" else "Which phone is it going to?")
                    if (phones.isEmpty()) Text("Pair the two phones first.", color = MaterialTheme.colorScheme.error)
                    phones.forEach { p ->
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Checkbox(checked = peer?.id == p.id, onCheckedChange = {
                                peer = p
                                if (role == Role.NEW) {
                                    runCatching {
                                        Ferry.node.value?.setMigrateFrom(p.id, Migrate.Importer(ctx.applicationContext, p.name))
                                    }.onSuccess { status = "Ready. Start on ${p.name}, and keep both phones open on this screen." }
                                        .onFailure { status = "Couldn't start: ${it.message}" }
                                }
                            })
                            Text(p.name)
                        }
                    }
                }
            }
            if (role == Role.OLD && peer != null) {
                Text("What to move")
                Migrate.Category.entries.forEach { c ->
                    val n = counts.firstOrNull { it.category == c }
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Checkbox(checked = c in picked, onCheckedChange = { picked = if (it) picked + c else picked - c })
                        Text(c.label + (n?.let { " (${it.count})" } ?: ""))
                    }
                }
                Button(enabled = progress == null && picked.isNotEmpty(), onClick = {
                    val node = Ferry.node.value ?: return@Button
                    val to = peer ?: return@Button
                    scope.launch {
                        val r = withContext(Dispatchers.IO) {
                            Migrate.send(ctx.applicationContext, node, to.id, picked, to.platform) { d, t -> progress = d to t }
                        }
                        progress = null
                        status = summary(r)
                    }
                }) { Text("Start moving") }
            }
            progress?.let { (d, t) ->
                LinearProgressIndicator(progress = { if (t == 0) 1f else d.toFloat() / t }, modifier = Modifier.padding(vertical = 4.dp))
                Text("$d of $t")
            }
            if (status.isNotEmpty()) Text(status)
            if (role == Role.NEW) report?.let { Text(summary(it)) }
            OutlinedButton(onClick = onDone) { Text("Close") }
        }
    }
}

/** The report in a few lines: what moved, then what couldn't and the official way for it. */
fun summary(r: FfiEvent.MigrateReport): String = buildString {
    appendLine(if (r.finished) "Done." else "Stopped before the end. Start again to pick up where it was.")
    r.moved.forEach { appendLine("${it.count} ${it.category} moved") }
    r.skipped.forEach { s ->
        append("${s.what}: ${s.reason}")
        if (s.count > 0u) append(" (${s.count})")
        if (s.route.isNotEmpty()) append(". ${s.route}")
        appendLine()
    }
}.trim()
