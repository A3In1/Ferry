package dev.ferry.android

import android.content.Context
import android.content.Intent
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.ferry.android.screen.ControlService
import dev.ferry.android.screen.Screen
import dev.ferry.android.screen.ScreenPrefs
import dev.ferry.core.FfiPeer
import dev.ferry.core.coreVersion

class BluetoothUi(
    val allowed: Boolean, val canAssociate: Boolean, val associated: Boolean,
    val onAllow: () -> Unit, val onAssociate: () -> Unit,
    /** Android 17: the local network permission (null below 17, where it isn't needed). */
    val lanAllowed: Boolean? = null,
    val onFindMac: () -> Unit = {},
)

class HomeUi(
    val listenerOn: Boolean, val dndAccess: Boolean, val notifsOn: Boolean, val bluetooth: BluetoothUi,
    val onScan: () -> Unit, val onPaste: () -> Unit, val onSend: () -> Unit,
    val onGrant: (Grant, Boolean) -> Unit, val onFix: (Grant) -> Unit, val onControl: (Boolean) -> Unit,
    val onAllowNotifications: () -> Unit, val onAllOn: () -> Unit,
)

/** The Sharing tab's groups, by which way things go. */
internal val TO_COMPUTER = listOf(Grant.NOTIFICATIONS, Grant.MESSAGES, Grant.CALLS, Grant.BATTERY)
internal val BOTH_WAYS = listOf(Grant.CLIPBOARD, Grant.LINKS, Grant.MEDIA, Grant.DND)
internal val COMPUTER_USES = listOf(Grant.FILES, Grant.CAMERA, Grant.SOUND, Grant.REMOTE, Grant.RING)

private val COMPUTERS = setOf("macos", "windows", "linux")

/** Tabs, then the pages opened from them ([parent] is where Back goes). */
private enum class Page(val title: String, val parent: Page? = null) {
    HOME("Ferry"), SHARING("Sharing"), DEVICES("Devices"),
    PHOTOS("Photos and scans", SHARING), HOTSPOT("Instant hotspot", SHARING), UNLOCK("Unlock your computers", SHARING),
    NEARBY("Share nearby", HOME), CONNECTION("Connection", DEVICES),
}

@Composable
fun Home(ui: HomeUi) {
    val ctx = LocalContext.current
    val node by Ferry.node.collectAsStateWithLifecycle()
    val peers by Ferry.peers.collectAsStateWithLifecycle()
    var page by rememberSaveable { mutableStateOf(Page.HOME) }
    var remoteFor by remember { mutableStateOf<List<FfiPeer>?>(null) }
    val up = page.parent ?: Page.HOME.takeIf { page != Page.HOME }
    BackHandler(up != null) { up?.let { page = it } }
    val openRemote = {
        val computers = peers.filter { it.platform in COMPUTERS }
        when (computers.size) {
            0 -> Ferry.toast(ctx, "Pair a computer first")
            1 -> PhoneRemote.open(ctx, computers[0].id)
            else -> remoteFor = computers
        }
    }

    Scaffold(bottomBar = {
        NavigationBar {
            val tab = page.parent ?: page
            Tab("Home", Icons.home, tab == Page.HOME) { page = Page.HOME }
            Tab("Remote", Icons.pointer, false, openRemote) // full screen, so it never stays selected
            Tab("Sharing", Icons.shield, tab == Page.SHARING) { page = Page.SHARING }
            Tab("Devices", Icons.phone, tab == Page.DEVICES) { page = Page.DEVICES }
        }
    }) { pad ->
        // key: each page starts at its top
        androidx.compose.runtime.key(page) {
            Box(Modifier.fillMaxSize().padding(pad).verticalScroll(rememberScrollState()), contentAlignment = Alignment.TopCenter) {
                Column(
                    Modifier.widthIn(max = if (page == Page.HOME) 1000.dp else 640.dp).fillMaxWidth().padding(horizontal = 20.dp).padding(top = 8.dp, bottom = 24.dp),
                    verticalArrangement = Arrangement.spacedBy(24.dp),
                ) {
                    TitleBar(page, onBack = { page.parent?.let { page = it } }, onAdd = ui.onScan.takeIf { node != null && peers.isNotEmpty() && page.parent == null })
                    when (page) {
                        Page.HOME -> HomePage(ui, openRemote) { page = Page.NEARBY }
                        Page.SHARING -> SharingPage(ui) { page = it }
                        Page.DEVICES -> DevicesPage(ui) { page = Page.CONNECTION }
                        Page.PHOTOS -> PhotosPage(peers)
                        Page.HOTSPOT -> HotspotPage(peers)
                        Page.UNLOCK -> UnlockPage(peers)
                        Page.NEARBY -> Group { NearbySection() }
                        Page.CONNECTION -> ConnectionPage(ui.bluetooth, node != null)
                    }
                }
            }
        }
    }

    remoteFor?.let { list ->
        AlertDialog(
            onDismissRequest = { remoteFor = null },
            title = { Text("Use as a remote for") },
            text = { Column { list.forEach { p -> TextButton(onClick = { remoteFor = null; PhoneRemote.open(ctx, p.id) }, modifier = Modifier.fillMaxWidth()) { Text(p.name) } } } },
            confirmButton = { TextButton(onClick = { remoteFor = null }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun androidx.compose.foundation.layout.RowScope.Tab(name: String, icon: ImageVector, selected: Boolean, onClick: () -> Unit) = NavigationBarItem(
    selected = selected, onClick = onClick, icon = { Icon(icon, null) }, label = { Text(name) },
    colors = NavigationBarItemDefaults.colors(selectedTextColor = MaterialTheme.colorScheme.onSurface),
)

@Composable
private fun TitleBar(page: Page, onBack: () -> Unit, onAdd: (() -> Unit)?) = Row(Modifier.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
    if (page.parent != null) Box(
        Modifier.padding(end = 4.dp).size(48.dp).clip(CircleShape).clickable(role = Role.Button, onClick = onBack).semantics { contentDescription = "Back" },
        contentAlignment = Alignment.Center,
    ) { Icon(Icons.back, null) }
    Text(
        page.title, fontSize = if (page.parent == null) 32.sp else 24.sp, lineHeight = 38.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.5).sp,
        modifier = Modifier.weight(1f).semantics { heading() },
    )
    if (onAdd != null) Box(
        Modifier.size(48.dp).clip(CircleShape).background(MaterialTheme.colorScheme.surfaceContainerHighest)
            .clickable(role = Role.Button, onClick = onAdd).semantics { contentDescription = "Add a device" },
        contentAlignment = Alignment.Center,
    ) { Icon(Icons.plus, null) }
}

// ---- Home ----

@Composable
private fun HomePage(ui: HomeUi, onRemote: () -> Unit, onNearby: () -> Unit) {
    val ctx = LocalContext.current
    val node by Ferry.node.collectAsStateWithLifecycle()
    val status by Ferry.status.collectAsStateWithLifecycle()
    val peers by Ferry.peers.collectAsStateWithLifecycle()
    val nearby by Ferry.nearby.collectAsStateWithLifecycle()
    val usb by Ferry.usb.collectAsStateWithLifecycle()
    val ble by Ferry.ble.collectAsStateWithLifecycle()
    val internet by Ferry.internet.collectAsStateWithLifecycle()
    val recent by Ferry.recent.collectAsStateWithLifecycle()
    val transfers by Transfers.cards.collectAsStateWithLifecycle()
    val pairing by Ferry.pairing.collectAsStateWithLifecycle()
    val running = node != null
    val links = { p: FfiPeer -> Ferry.links(p.id, nearby, usb, ble, internet) }

    if (!ui.notifsOn) Notice(
        "Notifications are off",
        "You won't see pairing requests, received files or Find my phone until you allow them.",
        "Allow notifications", ui.onAllowNotifications,
    )
    val stopped = status == FerryService.STOPPED
    if (stopped || status.startsWith(FerryService.FAILED)) Notice(
        if (stopped) "Ferry is stopped" else "Ferry couldn't start",
        if (stopped) "Your computers can't reach this phone until you start Ferry again." else status.removePrefix(FerryService.FAILED),
        "Start Ferry",
    ) { FerryService.start(ctx) }

    if (peers.isEmpty()) {
        PairCard(running, pairing, ui.onScan, ui.onPaste)
        Activity(transfers, recent)
        return
    }
    val shown = peers.firstOrNull { links(it).isNotEmpty() } ?: peers[0]
    BoxWithConstraints {
        val art = if (maxWidth < 340.dp) 170.dp else 250.dp
        val device: @Composable (Modifier) -> Unit = { m ->
            Column(m, horizontalAlignment = Alignment.CenterHorizontally) {
                DeviceArt(shown.platform, art)
                Column(
                    Modifier.padding(top = 18.dp, bottom = 20.dp).semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    val via = links(shown)
                    Text(shown.name, fontSize = 22.sp, lineHeight = 28.sp, fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Box(Modifier.size(8.dp).background(if (running && via.isNotEmpty()) FerryGreen else MaterialTheme.colorScheme.outline, CircleShape))
                        Text(
                            when {
                                !running -> if (stopped) "Stopped" else "Starting Ferry…"
                                via.isEmpty() -> "Not connected"
                                else -> "Connected over ${joinAnd(via)}"
                            },
                            fontSize = 15.sp, color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    val others = peers.count { it.id != shown.id && links(it).isNotEmpty() }
                    if (others > 0) Text("and ${count(others, "more device")}", fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                if (pairing) Busy("Pairing…")
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Tile("Files", Icons.folder, "Send files", running, main = true, onClick = ui.onSend)
                    // The app has focus here, so Android lets it read the clipboard.
                    Tile("Clipboard", Icons.clipboard, "Send clipboard", running) { Clip.send(ctx, Clip.read(ctx)) }
                    Tile("Remote", Icons.pointer, "Use as a remote", running, onClick = onRemote)
                    Tile("Nearby", Icons.nearby, "Share with someone nearby", running, onClick = onNearby)
                }
            }
        }
        if (maxWidth >= 600.dp) Row(horizontalArrangement = Arrangement.spacedBy(32.dp)) {
            device(Modifier.weight(1f))
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(24.dp)) { Activity(transfers, recent) }
        } else Column(verticalArrangement = Arrangement.spacedBy(24.dp)) {
            device(Modifier.fillMaxWidth())
            Activity(transfers, recent)
        }
    }
}

@Composable
private fun androidx.compose.foundation.layout.RowScope.Tile(label: String, icon: ImageVector, about: String, enabled: Boolean, main: Boolean = false, onClick: () -> Unit) = Column(
    Modifier.weight(1f).heightIn(min = 68.dp).alpha(if (enabled) 1f else 0.45f).clip(RoundedCornerShape(14.dp))
        .background(if (main) FerryBlue else MaterialTheme.colorScheme.surfaceContainer)
        .clickable(enabled = enabled, role = Role.Button, onClickLabel = about, onClick = onClick).padding(vertical = 10.dp),
    horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(6.dp, Alignment.CenterVertically),
) {
    val color = if (main) Color.White else MaterialTheme.colorScheme.primary
    Icon(icon, null, tint = color)
    Text(label, color = color, fontSize = 13.sp, lineHeight = 16.sp, fontWeight = FontWeight.Medium, maxLines = 1)
}

/** Running transfers first, then what happened lately. */
@Composable
private fun Activity(transfers: List<Transfers.Card>, recent: List<Recent>) {
    val done = recent.filter { r -> transfers.none { it.id == r.id } } // a running transfer's line is its card
    Group("Recent", big = true) {
        if (transfers.isEmpty() && done.isEmpty()) Text(
            "Files you send and receive show up here.",
            Modifier.padding(16.dp), color = MaterialTheme.colorScheme.onSurfaceVariant, fontSize = 15.sp,
        )
        transfers.forEachIndexed { i, t ->
            if (i > 0) Line(68)
            TransferRow(t)
        }
        done.forEachIndexed { i, r ->
            if (i > 0 || transfers.isNotEmpty()) Line(68)
            Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Thumb(if (r.text.startsWith("Received")) Icons.down else if (r.text.startsWith("Sent")) Icons.up else Icons.link, MaterialTheme.colorScheme.onSurfaceVariant, MaterialTheme.colorScheme.surfaceVariant)
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(r.text, fontSize = 16.sp, lineHeight = 21.sp, maxLines = 3, overflow = TextOverflow.Ellipsis)
                    r.progress?.takeIf { it < 1f }?.let { Bar(it) }
                }
            }
        }
    }
}

@Composable
private fun Thumb(icon: ImageVector, tint: Color, bg: Color) =
    Box(Modifier.size(40.dp).background(bg, RoundedCornerShape(9.dp)), contentAlignment = Alignment.Center) { Icon(icon, null, Modifier.size(22.dp), tint = tint) }

@Composable
private fun Bar(f: Float?) {
    val m = Modifier.fillMaxWidth().height(4.dp)
    val track = MaterialTheme.colorScheme.surfaceVariant
    if (f != null) LinearProgressIndicator(progress = { f }, modifier = m, color = FerryBlue, trackColor = track, drawStopIndicator = {})
    else LinearProgressIndicator(m, color = FerryBlue, trackColor = track)
}

/** Title, "File 2 of 3: name", bar, "12 MB of 40 MB · 25 MB/s · 2 s left", and Cancel. */
@Composable
private fun TransferRow(t: Transfers.Card) = Row(
    Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 12.dp, bottom = 12.dp).semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp),
) {
    val small = MaterialTheme.colorScheme.onSurfaceVariant
    Thumb(if (t.outgoing) Icons.up else Icons.down, MaterialTheme.colorScheme.primary, MaterialTheme.colorScheme.primaryContainer)
    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(5.dp)) {
        Text(t.title, fontSize = 16.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        t.files?.let { Text(it, fontSize = 13.sp, color = small, maxLines = 1, overflow = TextOverflow.Ellipsis) }
        if (t.running) Bar(t.fraction)
        Text(t.detail, fontSize = 13.sp, color = small)
    }
    if (t.running) TextButton(onClick = { Transfers.cancel(t.id) }, modifier = Modifier.semantics { contentDescription = "Cancel ${t.title}" }) { Text("Cancel") }
}

/** First run: one clear next step. */
@Composable
private fun PairCard(running: Boolean, pairing: Boolean, onScan: () -> Unit, onPaste: () -> Unit) = Column(horizontalAlignment = Alignment.CenterHorizontally) {
    DeviceArt("macos", 230.dp)
    Text("Connect your computer", Modifier.padding(top = 24.dp).semantics { heading() }, fontSize = 26.sp, lineHeight = 32.sp, fontWeight = FontWeight.Bold, textAlign = TextAlign.Center)
    Text(
        "Open Ferry on your computer and show its QR code. On a Mac, choose Add a Device in the Ferry window. On Windows and Linux, choose Add a device.",
        Modifier.padding(top = 8.dp, bottom = 24.dp).widthIn(max = 420.dp),
        fontSize = 16.sp, lineHeight = 22.sp, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
    if (pairing) Busy("Pairing with your computer…")
    MainButton(if (running) "Scan QR code" else "Starting Ferry…", running && !pairing, Modifier.widthIn(max = 420.dp).fillMaxWidth(), onScan)
    TextButton(onClick = onPaste, enabled = running && !pairing) { Text("Paste a pairing link") }
    Text(
        "Phone plugged into a Mac? Choose Pair over USB there instead. It needs USB debugging turned on.",
        Modifier.padding(top = 8.dp).widthIn(max = 420.dp), fontSize = 13.sp, lineHeight = 18.sp, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

@Composable
private fun Busy(text: String) = Row(Modifier.padding(bottom = 16.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
    CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
    Text(text, fontSize = 15.sp)
}

@Composable
private fun MainButton(text: String, enabled: Boolean = true, modifier: Modifier = Modifier, onClick: () -> Unit) = Button(
    onClick = onClick, enabled = enabled, modifier = modifier.heightIn(min = 50.dp),
    colors = ButtonDefaults.buttonColors(containerColor = FerryBlue, contentColor = Color.White),
) { Text(text, fontSize = 17.sp, fontWeight = FontWeight.SemiBold) }

// ---- Sharing ----

@Composable
private fun SharingPage(ui: HomeUi, open: (Page) -> Unit) {
    val ctx = LocalContext.current
    val peers by Ferry.peers.collectAsStateWithLifecycle()
    val on by Grants.on.collectAsStateWithLifecycle()
    val perPeer by PeerGrants.allowed.collectAsStateWithLifecycle()
    // Before pairing the switches mean nothing (unless one is still on).
    if (peers.isEmpty() && on.isEmpty()) {
        Text("Pair a computer first. Then choose here what it can see and use.", color = MaterialTheme.colorScheme.onSurfaceVariant, fontSize = 15.sp)
        return
    }
    Text("Your computers see only what you turn on.", Modifier.padding(top = 0.dp), color = MaterialTheme.colorScheme.onSurfaceVariant, fontSize = 15.sp)
    Group("From this phone to your computer") {
        TO_COMPUTER.forEachIndexed { i, g ->
            GrantRow(g, g in on, ui.onGrant, first = i == 0)
            PeerRows(g, g in on, peers, perPeer)
        }
        if (Grant.NOTIFICATIONS in on && !ui.listenerOn) Fix("Notification access is off, so notifications can't reach your computers.") { ui.onFix(Grant.NOTIFICATIONS) }
    }
    if (Grant.CALLS in on) Note("To talk on your Mac, pair the phone with the Mac in Bluetooth settings, then turn on Talk on the Mac (trial) in Ferry's settings on the Mac.")
    Group("Both ways") {
        BOTH_WAYS.forEachIndexed { i, g ->
            GrantRow(g, g in on, ui.onGrant, first = i == 0)
            PeerRows(g, g in on, peers, perPeer)
        }
        if (Grant.MEDIA in on && !ui.listenerOn) Fix("Notification access is off, so media controls can't reach your computers.") { ui.onFix(Grant.MEDIA) }
        if (Grant.DND in on && !ui.dndAccess) Fix("Do Not Disturb access is off, so your Mac can't change Do Not Disturb here.") { ui.onFix(Grant.DND) }
    }
    Group("Your computer can use") {
        COMPUTER_USES.forEachIndexed { i, g ->
            GrantRow(g, g in on, ui.onGrant, first = i == 0, unavailable = if (g == Grant.FILES) PhoneFiles.unavailable() else null, detail = true)
            // Files always lists the computers: only the ones switched on here can browse
            PeerRows(g, g in on, peers, perPeer, always = g == Grant.FILES)
        }
        val control by ControlService.instance.collectAsStateWithLifecycle()
        val controlOn = control != null
        LaunchedEffect(Unit) { ScreenPrefs.load(ctx) }
        val awake by ScreenPrefs.keepAwake.collectAsStateWithLifecycle()
        Line(60)
        SwitchRow("Cursor and keyboard", controlOn, "Your Mac can tap, scroll and type here with Share Cursor", Icons.pointer, Color(0xFF8E8E93)) { ui.onControl(controlOn) }
        if (controlOn) {
            // each computer needs its own yes: the service alone lets none of them in
            val allowed = perPeer[PeerGrants.CONTROL].orEmpty()
            peers.filter { it.platform in COMPUTERS }.forEach { p ->
                Line(60)
                SwitchRow(p.name, p.id in allowed, if (p.id in allowed) "Can tap and type here" else "Can't tap or type here", inset = 60) {
                    PeerGrants.set(PeerGrants.CONTROL, p.id, it)
                    if (!it) Screen.stopFor(p.id)
                }
            }
            Line(60)
            SwitchRow("Keep awake while sharing the cursor", awake, inset = 60) { ScreenPrefs.setKeepAwake(ctx, it) }
        }
    }
    Group("More") {
        OpenRow("Photos and scans", Icons.image, FerryBlue) { open(Page.PHOTOS) }
        Line(60)
        OpenRow("Instant hotspot", Icons.hotspot, FerryGreen) { open(Page.HOTSPOT) }
        if (peers.any { it.platform == "linux" }) { // Linux lock screens for now (spec 12)
            Line(60)
            OpenRow("Unlock your computers", Icons.shield, Color(0xFF5856D6)) { open(Page.UNLOCK) }
        }
    }
    Column {
        Group {
            ActionRow("Turn on all sharing", enabled = (Grant.entries - Grant.REMOTE - Grant.CAMERA - Grant.SOUND).any { it !in on }, onClick = ui.onAllOn)
            Line(16)
            ActionRow("Turn off all sharing", enabled = on.isNotEmpty(), color = MaterialTheme.colorScheme.error) { Grants.allOff(ctx) }
        }
        Note("Turn on all leaves Camera, Sound and Remote phone off.")
    }
}

/**
 * Under a switch that's on: one row per computer, since each needs its own yes. Shown when there's a
 * choice to make (several computers, or one not switched on), or always for [always].
 */
@Composable
private fun PeerRows(g: Grant, on: Boolean, peers: List<FfiPeer>, perPeer: Map<String, Set<String>>, always: Boolean = false) {
    if (!on) return
    val ctx = LocalContext.current
    val allowed = perPeer[g.key].orEmpty()
    val computers = peers.filter { it.platform in COMPUTERS }
    if (!always && computers.size < 2 && computers.all { it.id in allowed }) return
    computers.forEach { p ->
        Line(60)
        SwitchRow(p.name, p.id in allowed, if (p.id in allowed) "Gets ${g.label.lowercase()}" else "Doesn't get ${g.label.lowercase()}", inset = 60) {
            Grants.setPeer(ctx, g, p.id, it)
        }
    }
}

private fun look(g: Grant): Pair<ImageVector, Color> = when (g) {
    Grant.NOTIFICATIONS -> Icons.bell to Color(0xFFFF3B30)
    Grant.MESSAGES -> Icons.message to FerryGreen
    Grant.CALLS -> Icons.call to FerryGreen
    Grant.BATTERY -> Icons.battery to FerryGreen
    Grant.CLIPBOARD -> Icons.clipboard to FerryBlue
    Grant.LINKS -> Icons.link to FerryBlue
    Grant.MEDIA -> Icons.sound to Color(0xFFFF2D55)
    Grant.DND -> Icons.moon to Color(0xFF5856D6)
    Grant.FILES -> Icons.folder to FerryBlue
    Grant.CAMERA -> Icons.camera to Color(0xFF8E8E93)
    Grant.SOUND -> Icons.sound to Color(0xFFFF2D55)
    Grant.REMOTE -> Icons.phone to Color(0xFF5856D6)
    Grant.RING -> Icons.nearby to FerryGreen
}

/** [detail] shows what the switch does under its name; screen readers always hear it. */
@Composable
private fun GrantRow(g: Grant, checked: Boolean, onChange: (Grant, Boolean) -> Unit, first: Boolean, unavailable: String? = null, detail: Boolean = false) {
    val (icon, color) = look(g)
    if (!first) Line(60)
    SwitchRow(g.label, checked, unavailable ?: g.why.takeIf { detail }, icon, color, enabled = unavailable == null, spoken = g.why) { onChange(g, it) }
}

@Composable
private fun PhotosPage(peers: List<FfiPeer>) {
    val ctx = LocalContext.current
    val allowed by Photos.allowed.collectAsStateWithLifecycle()
    // asked when the first computer is allowed
    val access = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {}
    About("Computers you switch on here can show this phone's recent photos, copy the ones you pick, and ask you for a photo or a document scan, which you take here.")
    Computers(peers.filter { it.platform in COMPUTERS }) { p ->
        val on = p.id in allowed
        SwitchRow(p.name, on, if (on) "Can see recent photos and ask for photos and scans" else "Can't see this phone's photos") {
            Photos.set(p.id, it)
            if (it && !Photos.canRead(ctx)) access.launch(Photos.readPermission)
        }
    }
    if (allowed.isNotEmpty() && !Photos.canRead(ctx)) Fix("Photo access is off, so your computers can't see recent photos.") { access.launch(Photos.readPermission) }
}

@Composable
private fun HotspotPage(peers: List<FfiPeer>) {
    val allowed by Hotspot.allowed.collectAsStateWithLifecycle()
    val name by Hotspot.name.collectAsStateWithLifecycle()
    About("When a computer you pick here has no internet, this phone asks you to turn on your hotspot, and the computer joins it. Android doesn't let apps turn the hotspot on by themselves, so it takes one tap.")
    Group { HotspotSettings(peers.filter { it.platform in COMPUTERS }, allowed, name) }
}

@Composable
private fun UnlockPage(peers: List<FfiPeer>) {
    val ctx = LocalContext.current
    val allowed by Unlock.allowed.collectAsStateWithLifecycle()
    val unavailable = remember { Unlock.unavailable(ctx) }
    About("A computer switched on here can ask this phone to unlock its lock screen. You confirm each time with your fingerprint, face or screen lock, only nearby, and its password always works too.")
    Computers(peers.filter { it.platform == "linux" }) { p ->
        val on = p.id in allowed
        val code = remember(p.id, on) { if (on) Unlock.code(p.id) else null }
        SwitchRow(
            p.name, on,
            unavailable ?: if (on) "Can ask to unlock. Code ${code ?: "unknown"}: check the computer shows the same" else "Can't ask this phone to unlock it",
            enabled = unavailable == null,
        ) { Unlock.set(ctx, p.id, it)?.let { why -> Ferry.toast(ctx, why) } }
    }
}

@Composable
private fun Computers(peers: List<FfiPeer>, row: @Composable (FfiPeer) -> Unit) = Group {
    if (peers.isEmpty()) Text("No computer paired yet.", Modifier.padding(16.dp), color = MaterialTheme.colorScheme.onSurfaceVariant)
    peers.forEachIndexed { i, p ->
        if (i > 0) Line(16)
        row(p)
    }
}

// ---- Devices ----

@Composable
private fun DevicesPage(ui: HomeUi, onConnection: () -> Unit) {
    val ctx = LocalContext.current
    val node by Ferry.node.collectAsStateWithLifecycle()
    val peers by Ferry.peers.collectAsStateWithLifecycle()
    val nearby by Ferry.nearby.collectAsStateWithLifecycle()
    val usb by Ferry.usb.collectAsStateWithLifecycle()
    val ble by Ferry.ble.collectAsStateWithLifecycle()
    val internet by Ferry.internet.collectAsStateWithLifecycle()
    val pairing by Ferry.pairing.collectAsStateWithLifecycle()
    var forgetting by remember { mutableStateOf<FfiPeer?>(null) }
    val running = node != null

    Group {
        peers.forEach { p ->
            val via = Ferry.links(p.id, nearby, usb, ble, internet)
            Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 12.dp, bottom = 12.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                Box(Modifier.size(60.dp, 38.dp), contentAlignment = Alignment.Center) { DeviceArt(p.platform, 60.dp) }
                Column(Modifier.weight(1f)) {
                    Text(p.name, fontSize = 17.sp)
                    Text(if (via.isEmpty()) "Not connected right now" else "Connected over ${joinAnd(via)}", fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                TextButton(onClick = { forgetting = p }, modifier = Modifier.semantics { contentDescription = "Forget ${p.name}" }) { Text("Forget") }
            }
            Line(16)
        }
        ActionRow(if (pairing) "Pairing…" else "Add a device", enabled = running && !pairing, onClick = ui.onScan)
        Line(16)
        ActionRow("Paste a pairing link", enabled = running && !pairing, onClick = ui.onPaste)
    }
    Group {
        OpenRow("Connection", onClick = onConnection)
        // P12: phone to phone, after setup
        if (peers.any { it.platform !in COMPUTERS }) {
            Line(16)
            OpenRow("Move to a new phone") { ctx.startActivity(Intent(ctx, NewPhoneActivity::class.java)) }
        }
    }
    // remember: these are binder / FFI calls.
    val version = remember { "Ferry ${versionName(ctx)}, core ${coreVersion()}" }
    Note(listOfNotNull(node?.deviceName()?.let { "This phone: $it" }, version).joinToString("\n"))

    forgetting?.let { p ->
        AlertDialog(
            onDismissRequest = { forgetting = null },
            title = { Text("Forget ${p.name}?") },
            text = { Text("This phone stops sharing with ${p.name}, and it can't connect any more. To use them together again, pair from the computer.") },
            confirmButton = { TextButton(onClick = { forgetting = null; Ferry.forget(ctx, p) }) { Text("Forget", color = MaterialTheme.colorScheme.error) } },
            dismissButton = { TextButton(onClick = { forgetting = null }) { Text("Cancel") } },
        )
    }
}

private fun versionName(ctx: Context) =
    runCatching { ctx.packageManager.getPackageInfo(ctx.packageName, 0).versionName }.getOrNull().orEmpty()

@Composable
private fun ConnectionPage(ui: BluetoothUi, running: Boolean) {
    val ctx = LocalContext.current
    val usb by Ferry.usbListening.collectAsStateWithLifecycle()
    About("Ferry finds your computer on the same Wi-Fi, over a USB cable, or over Bluetooth when neither is around.")
    Group {
        ui.lanAllowed?.let { lan ->
            InfoRow(
                "Wi-Fi",
                if (lan) "On. Ferry finds your computer on the same Wi-Fi."
                else "Nearby devices is off, so Ferry can't look for your computer on the Wi-Fi. Allow it, or pick your computer from Android's list each time.",
            ) {
                if (!lan) {
                    TextButton(onClick = ui.onFindMac, enabled = running) { Text("Find computer") }
                    TextButton(onClick = ui.onAllow) { Text("Allow") }
                }
            }
            Line(16)
        }
        InfoRow("USB cable", if (usb) "Ready. Plug into your computer to connect (needs USB debugging)." else "Not available right now")
        if (Ble.supported) {
            Line(16)
            InfoRow(
                "Bluetooth",
                if (ui.allowed) "On. A slow backup link when there's no shared Wi-Fi or cable." else "Off. Lets Ferry notice your computer nearby and keep a slow backup link. Ferry doesn't use your location.",
            ) { if (!ui.allowed) TextButton(onClick = ui.onAllow) { Text("Allow") } }
            if (ui.canAssociate) {
                Line(16)
                InfoRow(
                    "Start in the background",
                    if (ui.associated) "On. Android can start Ferry when your computer comes into Bluetooth range."
                    else "Pick your computer once, so Android can start Ferry when it comes into range. Needs Bluetooth and Location on.",
                ) { if (!ui.associated) TextButton(onClick = ui.onAssociate, enabled = running && ui.allowed) { Text("Set up") } }
            }
        }
    }
    Column {
        Group {
            if (running) ActionRow("Stop Ferry", color = MaterialTheme.colorScheme.error) { FerryService.stop(ctx) }
            else ActionRow("Start Ferry") { FerryService.start(ctx) }
        }
        Note("While Ferry is stopped, your computers can't reach this phone.")
    }
}

// ---- Pieces ----

/** A titled white card of rows. */
@Composable
private fun Group(title: String? = null, big: Boolean = false, content: @Composable ColumnScope.() -> Unit) = Column {
    title?.let {
        if (big) Text(it, Modifier.padding(bottom = 10.dp).semantics { heading() }, fontSize = 20.sp, fontWeight = FontWeight.SemiBold)
        else Text(it, Modifier.padding(start = 16.dp, bottom = 7.dp).semantics { heading() }, fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    Surface(shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surfaceContainer, modifier = Modifier.fillMaxWidth()) { Column(content = content) }
}

@Composable
private fun About(text: String) = Text(text, fontSize = 15.sp, lineHeight = 21.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun Note(text: String) = Text(text, Modifier.padding(horizontal = 16.dp, vertical = 8.dp), fontSize = 13.sp, lineHeight = 18.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)

/** Starts where the text above it starts. */
@Composable
private fun Line(inset: Int) = HorizontalDivider(Modifier.padding(start = inset.dp), thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)

@Composable
private fun Row(name: String, about: String?, modifier: Modifier, icon: ImageVector?, color: Color, inset: Int, end: @Composable () -> Unit) = Row(
    modifier.fillMaxWidth().heightIn(min = 54.dp).padding(start = inset.dp, end = 16.dp, top = 8.dp, bottom = 8.dp),
    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp),
) {
    if (icon != null) Box(Modifier.size(30.dp).background(color, RoundedCornerShape(7.dp)), contentAlignment = Alignment.Center) { Icon(icon, null, Modifier.size(19.dp), tint = Color.White) }
    Column(Modifier.weight(1f)) {
        Text(name, fontSize = 17.sp, lineHeight = 22.sp)
        about?.let { Text(it, fontSize = 13.sp, lineHeight = 18.sp, color = MaterialTheme.colorScheme.onSurfaceVariant) }
    }
    end()
}

/** The whole row toggles (one touch target, read as a switch). */
@Composable
private fun SwitchRow(
    name: String, checked: Boolean, about: String? = null, icon: ImageVector? = null, color: Color = Color.Unspecified,
    enabled: Boolean = true, inset: Int = 16, spoken: String? = null, onChange: (Boolean) -> Unit,
) = Row(
    name, about,
    Modifier.toggleable(checked, enabled = enabled, role = Role.Switch, onValueChange = onChange)
        .then(if (spoken != null && about == null) Modifier.semantics { contentDescription = "$name. $spoken" } else Modifier),
    icon, color, inset,
) { FerrySwitch(checked, enabled) }

@Composable
private fun OpenRow(name: String, icon: ImageVector? = null, color: Color = Color.Unspecified, onClick: () -> Unit) =
    Row(name, null, Modifier.clickable(role = Role.Button, onClick = onClick), icon, color, 16) {
        Icon(Icons.chevron, null, Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
    }

@Composable
private fun ActionRow(name: String, enabled: Boolean = true, color: Color = MaterialTheme.colorScheme.primary, onClick: () -> Unit) = Box(
    Modifier.fillMaxWidth().heightIn(min = 54.dp).alpha(if (enabled) 1f else 0.45f).clickable(enabled = enabled, role = Role.Button, onClick = onClick).padding(horizontal = 16.dp),
    contentAlignment = Alignment.CenterStart,
) { Text(name, fontSize = 17.sp, color = color) }

@Composable
private fun InfoRow(name: String, about: String, end: @Composable () -> Unit = {}) = Row(name, about, Modifier, null, Color.Unspecified, 16, end)

/** A switch that is on but missing access: says what's wrong and how to fix it. */
@Composable
private fun Fix(text: String, onFix: () -> Unit) = Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) {
    Text(text, fontSize = 15.sp, lineHeight = 20.sp, color = MaterialTheme.colorScheme.error)
    TextButton(onClick = onFix) { Text("Allow access") }
}

@Composable
private fun Notice(title: String, text: String, button: String, onClick: () -> Unit) = Group {
    Column(Modifier.padding(16.dp)) {
        Text(title, fontSize = 17.sp, fontWeight = FontWeight.SemiBold)
        Text(text, Modifier.padding(top = 2.dp), fontSize = 15.sp, lineHeight = 20.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.height(14.dp))
        MainButton(button, onClick = onClick)
    }
}
