package dev.ferry.android

import android.Manifest
import android.app.NotificationManager
import android.content.Intent
import android.content.SharedPreferences
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.edit
import androidx.core.net.toUri
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import dev.ferry.android.screen.ControlService
import dev.ferry.core.FfiPeer
import java.net.NetworkInterface
import kotlinx.coroutines.launch

/** A dialog before Android asks (or before sending the user to Settings): [go] runs on [button]. */
class Explain(val title: String, val text: String, val button: String, val go: () -> Unit)

class MainActivity : ComponentActivity() {
    private var scanning by mutableStateOf(false)
    private var typing by mutableStateOf(false)
    private var pasting by mutableStateOf(false)
    private var toSend by mutableStateOf<List<Uri>?>(null)
    private var listenerOn by mutableStateOf(false)
    private var dndAccess by mutableStateOf(false)
    private var notifsOn by mutableStateOf(true)
    private var btAllowed by mutableStateOf(false)
    private var lanAllowed by mutableStateOf(true)
    private var associated by mutableStateOf(false)
    private var explain by mutableStateOf<Explain?>(null)
    /** Sent to Settings for this grant's access: switched on in onResume if it was given. */
    private var pending: Grant? = null
    /** "Turn on all sharing": the grants still to go, one explain/ask at a time; "Not now" clears it. */
    private val allQueue = ArrayDeque<Grant>()
    private val asked: SharedPreferences by lazy { getSharedPreferences("asked", MODE_PRIVATE) }

    private val askNotifications = registerForActivityResult(ActivityResultContracts.RequestPermission()) { notifsOn = notificationsOn() }
    private val askCamera = registerForActivityResult(ActivityResultContracts.RequestPermission()) { ok ->
        if (ok) scanning = true else Ferry.toast(this, "Ferry needs the camera to scan the QR code. You can paste the pairing link instead.")
    }
    private val askBluetooth = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        btAllowed = Ble.allowed(this)
        val lanBefore = lanAllowed
        lanAllowed = Lan.allowed(this)
        if (lanAllowed && !lanBefore) FerryService.instance?.readvertise() // start looking on the Wi-Fi now
        when {
            !lanAllowed -> Ferry.toast(this, "Nearby devices stays off. Ferry still reaches your computer over USB, and you can pick it from Android's list.")
            btAllowed -> Ble.sync(this)
            Ble.supported -> Ferry.toast(this, "Bluetooth stays off. Ferry still reaches your computer over Wi-Fi or USB.")
        }
    }

    /** Bluetooth and, on Android 17, local network: one Nearby devices question. */
    private fun askNearby() {
        val perms = Lan.nearbyPermissions()
        if (perms.isEmpty()) return
        request(perms.toList(), "Nearby devices") { askBluetooth.launch(perms) }
    }
    private val associate = registerForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) {
        associated = Cdm.associated(this)
        if (associated) Ferry.toast(this, "Ferry can now start by itself when your computer is nearby")
    }
    /** Messages / Calls: the switch turns on only once Android grants all of the feature's permissions. */
    private val askGrant = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { r ->
        val g = Grant.entries.firstOrNull { it.permissions.isNotEmpty() && r.keys.containsAll(it.permissions) } ?: return@registerForActivityResult
        if (r.values.all { it }) Grants.set(this, g, true)
        else Ferry.toast(this, "${g.label} stays off. It needs every permission Android asked about.")
        nextOfAll()
    }
    /** Files: the switch turns on only once All files access is granted. */
    private val askStorage = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        if (PhoneFiles.accessGranted()) Grants.set(this, Grant.FILES, true)
        else Ferry.toast(this, "Files stays off. It needs All files access for Ferry.")
        nextOfAll()
    }
    private val pickFiles = registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) toSend = uris
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) {
            handle(intent)
            if (Build.VERSION.SDK_INT >= 33 && !granted(Manifest.permission.POST_NOTIFICATIONS)) {
                request(listOf(Manifest.permission.POST_NOTIFICATIONS), "Notifications", quiet = true) {
                    askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS)
                }
            } else if (!Lan.allowed(this)) {
                // Android 17: without it Ferry can't even see the Mac on the Wi-Fi; ask once, up front
                val perms = Lan.nearbyPermissions()
                request(perms.toList(), "Nearby devices", quiet = true) { askBluetooth.launch(perms) }
            }
        }
        setContent {
            FerryTheme {
                if (scanning) {
                    BackHandler { scanning = false }
                    Scanner(onDone = { scanning = false }, onPaste = { scanning = false; pasting = true }, onType = { scanning = false; typing = true })
                } else {
                    Home(
                        HomeUi(
                            listenerOn = listenerOn,
                            dndAccess = dndAccess,
                            notifsOn = notifsOn,
                            bluetooth = BluetoothUi(
                                allowed = btAllowed,
                                canAssociate = Cdm.available(this),
                                associated = associated,
                                // Bluetooth and local network are one Nearby devices question (P4.1)
                                onAllow = ::askNearby,
                                onAssociate = { Cdm.associate(this, BLE_PREFIX_HEX) { associate.launch(IntentSenderRequest.Builder(it).build()) } },
                                lanAllowed = if (Lan.needed) lanAllowed else null,
                                onFindMac = { Ferry.findMac(this) },
                            ),
                            onScan = {
                                if (granted(Manifest.permission.CAMERA)) scanning = true
                                else request(listOf(Manifest.permission.CAMERA), "Camera") { askCamera.launch(Manifest.permission.CAMERA) }
                            },
                            onPaste = { pasting = true },
                            onSend = { pickFiles.launch(arrayOf("*/*")) },
                            onGrant = { g, on -> if (on) turnOn(g) else Grants.set(this, g, false) },
                            onFix = ::turnOn,
                            onControl = ::explainControl,
                            onAllowNotifications = ::allowNotifications,
                            onAllOn = ::turnOnAll,
                        ),
                    )
                }
                if (pasting) PasteDialog(onDismiss = { pasting = false }) { ticket ->
                    pasting = false
                    Ferry.pair(this, ticket)
                }
                toSend?.let { uris ->
                    PeerPicker(uris.size, onDismiss = { toSend = null }) { peer ->
                        toSend = null
                        lifecycleScope.launch { Ferry.sendPicked(this@MainActivity, peer, uris) }
                    }
                }
                explain?.let { e ->
                    AlertDialog(
                        onDismissRequest = { explain = null; allQueue.clear() },
                        title = { Text(e.title) },
                        text = { Text(e.text) },
                        confirmButton = { TextButton(onClick = { explain = null; e.go() }) { Text(e.button) } },
                        dismissButton = { TextButton(onClick = { explain = null; allQueue.clear() }) { Text("Not now") } },
                    )
                }
                PairPromptDialog()
                LinkPairDialog()
                if (typing) TypeCodeDialog(onDismiss = { typing = false })
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    override fun onStart() {
        super.onStart()
        Ferry.uiVisible++
        // Visible activity: allowed to start the foreground service (Android 12+ background rule).
        FerryService.start(this)
        Ferry.refreshPeers()
    }

    override fun onResume() {
        super.onResume()
        listenerOn = FerryListener.enabled(this) // may have changed in system settings
        dndAccess = getSystemService(NotificationManager::class.java).isNotificationPolicyAccessGranted
        notifsOn = notificationsOn()
        btAllowed = Ble.allowed(this)
        lanAllowed = Lan.allowed(this)
        associated = Cdm.associated(this)
        // Permissions / All files access revoked in Settings: show the switch off rather than on-but-silent.
        Grants.on.value.filter { !Grants.allowed(this, it) }.forEach { Grants.set(this, it, false) }
        // Back from Settings: the switch turns on only if the access was really given.
        pending?.let { g ->
            pending = null
            when {
                ready(g) -> Grants.set(this, g, true)
                g in Grants -> Ferry.toast(this, "${g.label} still can't work without that access")
                else -> Ferry.toast(this, "${g.label} stays off. Ferry wasn't given the access it needs.")
            }
            nextOfAll()
        }
        FerryService.instance?.let(Calls::sync)
    }

    override fun onStop() {
        Ferry.uiVisible--
        super.onStop()
    }

    /** Set by the notification's "Send clipboard": read once we have window focus. */
    private var clipPending = false

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus && clipPending) {
            clipPending = false
            Clip.send(this, Clip.read(this))
            moveTaskToBack(true) // back to whatever the user was doing
        }
    }

    private fun handle(intent: Intent?) {
        if (intent?.getBooleanExtra(Clip.EXTRA_SEND, false) == true) {
            intent.removeExtra(Clip.EXTRA_SEND)
            clipPending = true
            return
        }
        if (intent?.action != Intent.ACTION_VIEW) return
        // S5: a link from another app (or from the Mac over USB) only opens a question, and only
        // for a computer on this phone's own network.
        val ticket = Tickets.extract(intent.dataString) ?: return
        val own = runCatching { NetworkInterface.getNetworkInterfaces().toList().flatMap { it.inetAddresses.toList() } }.getOrDefault(emptyList())
        val local = Tickets.localOnly(ticket, own)
        if (local == null) {
            Ferry.toast(this, "That pairing link points outside your network, so Ferry won't use it. Scan the QR code in Ferry instead.")
            return
        }
        Ferry.linkTicket.value = local
    }

    private fun notificationsOn() = NotificationManagerCompat.from(this).areNotificationsEnabled()

    /** Every runtime permission and special access [g] needs is in place. */
    private fun ready(g: Grant) = g.permissions.all(::granted) &&
        (g != Grant.FILES || PhoneFiles.accessGranted()) &&
        (g != Grant.NOTIFICATIONS && g != Grant.MEDIA || FerryListener.enabled(this)) &&
        (g != Grant.DND || getSystemService(NotificationManager::class.java).isNotificationPolicyAccessGranted)

    private fun turnOnAll() {
        allQueue.clear()
        allQueue.addAll(Grant.entries.filter { it !in Grants && it != Grant.REMOTE && it != Grant.CAMERA && it != Grant.SOUND }) // remote phone, camera and sound are never bulk-enabled (S7)
        nextOfAll()
    }

    /** Turns on what needs nothing more, up to the next grant that has to ask; that one's answer continues. */
    private fun nextOfAll() {
        while (allQueue.isNotEmpty()) {
            val g = allQueue.removeFirst()
            if (g in Grants) continue
            if (ready(g)) { Grants.set(this, g, true); continue }
            if (g == Grant.FILES && PhoneFiles.unavailable() != null) continue
            return turnOn(g)
        }
    }

    /** A switch turned on: on right away if nothing is missing, else explain what Android will ask first. */
    private fun turnOn(g: Grant) {
        if (ready(g)) return Grants.set(this, g, true)
        if (g == Grant.FILES) PhoneFiles.unavailable()?.let { return Ferry.toast(this, it) }
        explain = when {
            !g.permissions.all(::granted) -> Explain("Turn on ${g.label}?", ASK_WHY.getValue(g), "Continue") {
                request(g.permissions, ASK_NAMES.getValue(g), then = g) { askGrant.launch(g.permissions.toTypedArray()) }
            }
            g == Grant.FILES -> Explain(
                "Allow All files access?",
                "Android will open All files access next. Turn it on for Ferry, then come back. Your Mac can browse and copy files only while Files is on here.",
                "Continue",
            ) { if (Build.VERSION.SDK_INT >= 30) settings { PhoneFiles.askAccess(this, askStorage::launch) } }
            g == Grant.DND -> Explain(
                "Allow Do Not Disturb access?",
                "Android will open Do Not Disturb access next. Allow it for Ferry, then come back, so your Mac can turn Do Not Disturb on and off here.",
                "Open settings",
            ) { pending = g; settings { startActivity(Intent(Settings.ACTION_NOTIFICATION_POLICY_ACCESS_SETTINGS)) } }
            else -> Explain(
                "Allow notification access?",
                "${g.label} needs notification access. Android will open it next: turn it on for Ferry, then come back. Ferry only sends what you turn on here.",
                "Open settings",
            ) { pending = g; settings { FerryListener.openSettings(this) } }
        }
    }

    /**
     * Asks Android for [perms] through [launch], unless it would refuse without asking (denied for good):
     * then explains how to allow [what] in Settings, and turns [then] on when the user comes back with it.
     */
    private fun request(perms: List<String>, what: String, then: Grant? = null, quiet: Boolean = false, launch: () -> Unit) {
        val missing = perms.filterNot(::granted)
        val before = asked.getStringSet("asked", null).orEmpty()
        if (missing.any { it in before && !shouldShowRequestPermissionRationale(it) }) {
            if (quiet) return
            explain = Explain(
                "Allow $what in Settings",
                "Android won't ask again. In Settings, open Permissions, allow $what for Ferry, then come back.",
                "Open settings",
            ) { pending = then; settings { startActivity(appSettings()) } }
            return
        }
        asked.edit { putStringSet("asked", before + missing) }
        launch()
    }

    private fun allowNotifications() {
        if (Build.VERSION.SDK_INT >= 33 && !granted(Manifest.permission.POST_NOTIFICATIONS)) {
            request(listOf(Manifest.permission.POST_NOTIFICATIONS), "Notifications") { askNotifications.launch(Manifest.permission.POST_NOTIFICATIONS) }
        } else {
            settings { startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, packageName)) }
        }
    }

    private fun explainControl(on: Boolean) {
        explain = if (on) {
            Explain("Turn off Ferry control?", "In Accessibility settings, open Ferry control and turn it off.", "Open settings") {
                settings { ControlService.openSettings(this) }
            }
        } else {
            Explain(
                "Turn on Ferry control?",
                "In Accessibility settings, find Ferry control (it may be under Installed apps or Downloaded apps) and turn it on. " +
                    "Your Mac can then tap, scroll and type here, only while Share Cursor is connected, with a Stop sharing notification the whole time.",
                "Open settings",
            ) { settings { ControlService.openSettings(this) } }
        }
    }

    private fun appSettings() = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, "package:$packageName".toUri())

    /** Opens a Settings screen; some OEM builds lack one, so fall back to Ferry's app page. */
    private fun settings(open: () -> Unit) {
        try {
            open()
        } catch (e: Exception) {
            Log.w(TAG, "settings screen unavailable", e)
            runCatching { startActivity(appSettings()) }.onFailure { Ferry.toast(this, "Couldn't open Settings. Open Settings → Apps → Ferry yourself.") }
        }
    }

    internal companion object {
        val ASK_WHY = mapOf(
            Grant.MESSAGES to "Android will ask to let Ferry read and send SMS and read your contacts. " +
                "Ferry uses them only to show your texts on your Mac, with names, and to send the replies you type there.",
            Grant.CALLS to "Android will ask to let Ferry see calls, read your call history, answer calls and read your contacts. " +
                "Ferry uses them only to show who's calling on your Mac, answer or decline from there, and list recent calls.",
            Grant.CAMERA to "Android will ask to let Ferry use the camera. The camera runs only while one of your computers is using it.",
            Grant.SOUND to "Android will ask to let Ferry record audio, which it needs to share this phone's sound. " +
                "Ferry sends only what apps play here, not the microphone, and Android asks again each time.",
        )
        /** As Android's Settings → Permissions names them. */
        val ASK_NAMES = mapOf(Grant.MESSAGES to "SMS and Contacts", Grant.CALLS to "Phone, Call logs and Contacts",
            Grant.CAMERA to "Camera", Grant.SOUND to "Microphone")
    }
}

/** Full-screen camera with the how-to on a readable surface (not text over the live image). */
@Composable
private fun Scanner(onDone: () -> Unit, onPaste: () -> Unit, onType: () -> Unit) {
    val ctx = LocalContext.current
    Box(Modifier.fillMaxSize()) {
        QrScanner(
            onTicket = { onDone(); Ferry.pair(ctx, it) },
            onError = { onDone(); Ferry.toast(ctx, it) },
            modifier = Modifier.fillMaxSize(),
        )
        Surface(
            shape = MaterialTheme.shapes.large,
            color = MaterialTheme.colorScheme.surfaceContainerHigh,
            modifier = Modifier.align(Alignment.BottomCenter).fillMaxWidth().padding(16.dp).padding(bottom = 24.dp),
        ) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Scan the QR code on your computer", style = MaterialTheme.typography.titleMedium)
                Text("In Ferry on your computer, show a QR code (Pair Your Phone… on a Mac, Show QR code on Windows and Linux) and point the camera at it.", style = MaterialTheme.typography.bodyMedium)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton(onClick = onDone) { Text("Cancel") }
                    TextButton(onClick = onPaste) { Text("Paste link instead") }
                    TextButton(onClick = onType) { Text("Type a code") }
                }
            }
        }
    }
}

@Composable
private fun PasteDialog(onDismiss: () -> Unit, onPair: (String) -> Unit) {
    var text by remember { mutableStateOf("") }
    val ticket = Tickets.extract(text)
    val bad = text.isNotBlank() && ticket == null
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Paste a pairing link") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("On a Mac, choose Pair Your Phone… and click Copy Pairing Link. Get the link to this phone, for example by emailing it to yourself, then paste it here.")
                OutlinedTextField(
                    value = text,
                    onValueChange = { text = it },
                    label = { Text("Pairing link") },
                    placeholder = { Text("ferry://pair?…") },
                    isError = bad,
                    supportingText = if (bad) ({ Text("That isn't a Ferry pairing link. It starts with ferry://pair?") }) else null,
                    minLines = 3,
                )
            }
        },
        confirmButton = { TextButton(onClick = { ticket?.let(onPair) }, enabled = ticket != null) { Text("Pair") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

/** Picks the computer to send to; skips the question when there is exactly one. */
@Composable
fun PeerPicker(files: Int, onDismiss: () -> Unit, onPick: (FfiPeer) -> Unit) {
    val node by Ferry.node.collectAsStateWithLifecycle()
    val peers by Ferry.peers.collectAsStateWithLifecycle()
    if (node != null && peers.size == 1) {
        LaunchedEffect(Unit) { onPick(peers[0]) }
        return
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (peers.isEmpty()) "Send ${count(files, "file")}" else "Send ${count(files, "file")} to") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                when {
                    node == null -> Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                        Text("Starting Ferry…")
                    }
                    peers.isEmpty() -> Text("No computer is paired yet. Open Ferry and scan the QR code on your computer first.")
                    else -> peers.forEach { p -> TextButton(onClick = { onPick(p) }, modifier = Modifier.fillMaxWidth()) { Text(p.name) } }
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

/** S5: a pairing link opened from outside the app shows who it pairs with and needs a tap. */
@Composable
private fun LinkPairDialog() {
    val ticket by Ferry.linkTicket.collectAsStateWithLifecycle()
    val t = ticket ?: return
    val ctx = LocalContext.current
    val name = Tickets.target(t) ?: "a device"
    AlertDialog(
        onDismissRequest = { Ferry.linkTicket.value = null },
        title = { Text("Pair with a computer?") },
        text = {
            Text(
                "A pairing link was opened from another app, a web page or a computer over USB. It says it's for “$name”, " +
                    "but anyone can write that name. Pair only if you just started pairing on your own computer.",
            )
        },
        confirmButton = { TextButton(onClick = { Ferry.linkTicket.value = null; Ferry.pair(ctx, t) }) { Text("Pair") } },
        dismissButton = { TextButton(onClick = { Ferry.linkTicket.value = null }) { Text("Cancel") } },
    )
}

/** The 6-digit code check, for pairings started on either side. */
@Composable
private fun PairPromptDialog() {
    val prompt by Ferry.prompt.collectAsStateWithLifecycle()
    val p = prompt ?: return
    AlertDialog(
        onDismissRequest = {}, // an explicit answer only
        title = { Text("Pair with ${p.peerName}?") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Check that ${p.peerName} shows the same code:")
                SelectionContainer {
                    Text(
                        p.code.chunked(3).joinToString(" "),
                        fontFamily = FontFamily.Monospace,
                        fontSize = 34.sp,
                        fontWeight = FontWeight.Bold,
                        // Digit by digit for TalkBack, not "one hundred twenty-three…".
                        modifier = Modifier.semantics { contentDescription = p.code.toList().joinToString(" ") },
                    )
                }
            }
        },
        confirmButton = { TextButton(onClick = { p.answer.complete(true) }) { Text("Match") } },
        dismissButton = { TextButton(onClick = { p.answer.complete(false) }) { Text("Doesn't match") } },
    )
}
