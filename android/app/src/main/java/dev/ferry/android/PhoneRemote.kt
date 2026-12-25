package dev.ferry.android

import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.draw.clip
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import dev.ferry.core.ControlLink
import dev.ferry.core.FfiControlListener
import dev.ferry.core.FfiEdge
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiSavedCommand
import dev.ferry.core.textKeys
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.abs

/**
 * The phone as a remote for a computer: a touchpad, a keyboard, a slide clicker, media keys and
 * the commands saved on the computer. Input goes over FSP2 like a computer's mouse and keyboard,
 * so the computer must allow this phone (off by default), shows its indicator, and
 * Ctrl+Alt+Esc (Control-Option-Escape on a Mac) stops it there.
 */
object PhoneRemote {
    /** HID usages (core/src/keymap.rs): arrows, page keys, space, escape, F5, media. */
    const val LEFT = 0x50
    const val RIGHT = 0x4F
    const val UP = 0x52
    const val DOWN = 0x51
    const val PAGE_UP = 0x4B
    const val PAGE_DOWN = 0x4E
    const val ESCAPE = 0x29
    const val BACKSPACE = 0x2A

    /** Mouse buttons as in core/src/fsp2.rs. */
    const val LEFT_CLICK = 1
    const val RIGHT_CLICK = 2
    const val MIDDLE_CLICK = 3
    const val ENTER = 0x28
    const val F5 = 0x3E
    const val MUTE = 0x7F
    const val VOLUME_UP = 0x80
    const val VOLUME_DOWN = 0x81
    const val PLAY_PAUSE = 0xF0
    const val NEXT = 0xF1
    const val PREVIOUS = 0xF2
    const val SHIFT = 0x02
    const val CONTROL = 0x01

    /** The arrow a Mac takes with Control for a three-finger swipe, as on its trackpad: left and
     * right switch Spaces, up opens Mission Control, down shows the app's windows. */
    fun swipeKey(dx: Float, dy: Float, min: Float): Int? = when {
        maxOf(abs(dx), abs(dy)) < min -> null
        abs(dx) > abs(dy) -> if (dx < 0) RIGHT else LEFT
        else -> if (dy < 0) UP else DOWN
    }

    /** The computer's saved commands, by computer, as it last said (with its note when empty). */
    val commands = MutableStateFlow<Map<String, Pair<List<FfiSavedCommand>, String>>>(emptyMap())
    val lastResult = MutableStateFlow<String?>(null)

    fun onCommands(peerId: String, e: FfiEvent.CommandList) {
        commands.value = commands.value + (peerId to (e.commands to e.note))
    }

    fun onResult(ctx: Context, peerId: String, e: FfiEvent.CommandResult) {
        val name = commands.value[peerId]?.first?.firstOrNull { it.id == e.id }?.name ?: "The command"
        lastResult.value = if (e.ok) "$name ran on ${Ferry.peerName(peerId)}" else "$name didn't run: ${e.detail}"
    }

    /** Touchpad movement scaled for a phone screen: slow moves stay precise, fast ones go far. */
    fun gain(speed: Float): Float = 1.6f + minOf(speed, 40f) / 20f

    fun open(ctx: Context, peerId: String) =
        ctx.startActivity(Intent(ctx, RemoteActivity::class.java).putExtra("peer", peerId))
}

class RemoteActivity : ComponentActivity() {
    private var link: ControlLink? = null
    private val status = MutableStateFlow("Connecting…")
    private lateinit var peer: String

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        peer = intent.getStringExtra("peer") ?: return finish()
        connect()
        setContent { FerryTheme { RemoteScreen() } }
    }

    private fun connect() {
        lifecycleScope.launch {
            val node = Ferry.awaitNode() ?: return@launch run { status.value = Ferry.NOT_RUNNING }
            try {
                val l = node.openControl(peer, object : FfiControlListener {
                    override fun onReturned(edge: FfiEdge, fraction: Float) {
                        // a pointer moved past the computer's edge: keep it there
                        link?.cross(FfiEdge.LEFT, 0.5f)
                    }
                    override fun onEnded(reason: UByte, detail: String) {
                        status.value = if (reason.toInt() == 3) "Allow this phone on ${Ferry.peerName(peer)}: under the phone's More, or in Ferry's menu on a Mac."
                        else "The remote ended. ${detail.ifEmpty { "" }}".trim()
                        link = null
                    }
                })
                l.cross(FfiEdge.LEFT, 0.5f)
                link = l
                status.value = ""
                node.sendEvent(peer, FfiEvent.CommandListRequest)
            } catch (e: Exception) {
                Log.w("FerryRemote", "open control: $e")
                status.value = "Couldn't reach ${Ferry.peerName(peer)}. ${e.friendly()}"
            }
        }
    }

    override fun onDestroy() {
        link?.let { l -> runCatching { l.end() } }
        link = null
        super.onDestroy()
    }

    private fun key(hid: Int, mods: Int = 0) {
        val l = link ?: return
        l.key(hid.toUShort(), true, mods.toUByte())
        l.key(hid.toUShort(), false, mods.toUByte())
    }

    private fun click(button: Int) {
        val l = link ?: return
        l.button(button.toUByte(), true)
        l.button(button.toUByte(), false)
    }

    private fun type(text: String) {
        for (k in textKeys(text)) key(k.hid.toInt(), k.modifiers.toInt())
    }

    private fun run(c: FfiSavedCommand) {
        lifecycleScope.launch {
            val node = Ferry.awaitNode() ?: return@launch
            runCatching { node.sendEvent(peer, FfiEvent.RunCommand(c.id)) }
                .onFailure { PhoneRemote.lastResult.value = "Couldn't reach ${Ferry.peerName(peer)}" }
        }
    }

    @Composable
    private fun RemoteScreen() {
        val msg by status.collectAsStateWithLifecycle()
        var tab by remember { mutableIntStateOf(0) }
        val tabs = listOf("Touchpad", "Slides", "Media", "Commands")
        Scaffold { pad ->
            Column(Modifier.padding(pad).fillMaxSize()) {
                Text("${Ferry.peerName(peer)} remote", style = MaterialTheme.typography.titleLarge, modifier = Modifier.padding(16.dp))
                if (msg.isNotEmpty()) Text(msg, modifier = Modifier.padding(horizontal = 16.dp), color = MaterialTheme.colorScheme.error)
                TabRow(selectedTabIndex = tab) {
                    tabs.forEachIndexed { i, t -> Tab(selected = tab == i, onClick = { tab = i }, text = { Text(t) }) }
                }
                when (tab) {
                    0 -> Touchpad()
                    1 -> Slides()
                    2 -> Media()
                    else -> Commands()
                }
            }
        }
    }

    @Composable
    private fun Touchpad() {
        var text by remember { mutableStateOf("") }
        // shortcut: swipes are for a Mac only; add Windows and Linux shortcuts when someone can try them there
        val mac = Ferry.peers.value.any { it.id == peer && it.platform == "macos" }
        Column(Modifier.padding(16.dp).fillMaxSize(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Box(
                Modifier.fillMaxWidth().weight(1f).clip(RoundedCornerShape(16.dp))
                    .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                    .semantics { contentDescription = "Touchpad: drag to move, tap to click, two fingers to scroll, three to swipe" }
                    .pointerInput(Unit) {
                        awaitEachGesture {
                            val down = awaitFirstDown()
                            var moved = 0f
                            var fingers = 1
                            var swipe = Offset.Zero
                            var swiped = false
                            var speed = 0f
                            val start = System.currentTimeMillis()
                            while (true) {
                                val ev = awaitPointerEvent()
                                val pressed = ev.changes.filter { it.pressed }
                                if (pressed.isEmpty()) break
                                fingers = maxOf(fingers, pressed.size)
                                val d = pressed.first().positionChange()
                                moved += abs(d.x) + abs(d.y)
                                // by the most fingers seen, so lifting them one by one doesn't move anything
                                if (fingers >= 3) {
                                    swipe += d
                                    val arrow = PhoneRemote.swipeKey(swipe.x, swipe.y, 48.dp.toPx())
                                    if (mac && !swiped && arrow != null) {
                                        swiped = true
                                        key(arrow, PhoneRemote.CONTROL)
                                    }
                                } else if (fingers == 2) link?.scroll(0f, -d.y / 40f, 0.toUByte())
                                else {
                                    // one gain for both directions, eased, so diagonals stay straight and the speed doesn't flicker
                                    speed += (d.getDistance() - speed) * 0.4f
                                    val g = PhoneRemote.gain(speed)
                                    link?.motion(d.x * g, d.y * g)
                                }
                                ev.changes.forEach { it.consume() }
                            }
                            if (moved < viewConfiguration.touchSlop && System.currentTimeMillis() - start < 300) {
                                click(when (fingers) { 1 -> PhoneRemote.LEFT_CLICK; 2 -> PhoneRemote.RIGHT_CLICK; else -> PhoneRemote.MIDDLE_CLICK })
                            }
                            down.consume()
                        }
                    },
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = { click(PhoneRemote.LEFT_CLICK) }, modifier = Modifier.weight(1f).semantics { contentDescription = "Left click" }) { Text("Left") }
                OutlinedButton(onClick = { click(PhoneRemote.MIDDLE_CLICK) }, modifier = Modifier.weight(1f).semantics { contentDescription = "Middle click" }) { Text("Middle") }
                OutlinedButton(onClick = { click(PhoneRemote.RIGHT_CLICK) }, modifier = Modifier.weight(1f).semantics { contentDescription = "Right click" }) { Text("Right") }
            }
            OutlinedTextField(
                value = text,
                onValueChange = { new ->
                    // type what was added; a shorter field means backspace
                    if (new.length > text.length && new.startsWith(text)) type(new.substring(text.length))
                    else if (new.length < text.length) repeat(text.length - new.length) { key(PhoneRemote.BACKSPACE) }
                    text = new
                },
                label = { Text("Type on the computer") },
                singleLine = true,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                keyboardActions = KeyboardActions(onSend = { key(PhoneRemote.ENTER); text = "" }),
                modifier = Modifier.fillMaxWidth(),
            )
            Text((if (mac) "Swipe with three fingers to switch desktops or open Mission Control. " else "") + "Letters and symbols are typed as on a US keyboard.", style = MaterialTheme.typography.bodySmall)
        }
    }

    @Composable
    private fun Slides() {
        Column(Modifier.padding(16.dp).fillMaxSize(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Button(onClick = { key(PhoneRemote.RIGHT) }, modifier = Modifier.fillMaxWidth().weight(1f)) { Text("Next slide") }
            Button(onClick = { key(PhoneRemote.LEFT) }, modifier = Modifier.fillMaxWidth().height(96.dp)) { Text("Previous slide") }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = { key(PhoneRemote.F5) }, modifier = Modifier.weight(1f)) { Text("Start (F5)") }
                OutlinedButton(onClick = { key(PhoneRemote.ESCAPE) }, modifier = Modifier.weight(1f)) { Text("End (Esc)") }
            }
        }
    }

    @Composable
    private fun Media() {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = { key(PhoneRemote.PREVIOUS) }, modifier = Modifier.weight(1f)) { Text("Previous") }
                Button(onClick = { key(PhoneRemote.PLAY_PAUSE) }, modifier = Modifier.weight(1f)) { Text("Play / pause") }
                OutlinedButton(onClick = { key(PhoneRemote.NEXT) }, modifier = Modifier.weight(1f)) { Text("Next") }
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = { key(PhoneRemote.VOLUME_DOWN) }, modifier = Modifier.weight(1f)) { Text("Volume down") }
                OutlinedButton(onClick = { key(PhoneRemote.MUTE) }, modifier = Modifier.weight(1f)) { Text("Mute") }
                OutlinedButton(onClick = { key(PhoneRemote.VOLUME_UP) }, modifier = Modifier.weight(1f)) { Text("Volume up") }
            }
            Text("A Mac takes the volume keys; play, next and previous work on Windows and Linux.", style = MaterialTheme.typography.bodySmall)
        }
    }

    @Composable
    private fun Commands() {
        val all by PhoneRemote.commands.collectAsStateWithLifecycle()
        val result by PhoneRemote.lastResult.collectAsStateWithLifecycle()
        val (list, note) = all[peer] ?: (emptyList<FfiSavedCommand>() to "Asking the computer…")
        DisposableEffect(Unit) { onDispose { PhoneRemote.lastResult.value = null } }
        Column(Modifier.padding(16.dp).verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (list.isEmpty()) Text(note.ifEmpty { "No commands saved on the computer." })
            list.forEach { c -> OutlinedButton(onClick = { run(c) }, modifier = Modifier.fillMaxWidth()) { Text(c.name) } }
            result?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
            TextButton(onClick = {
                lifecycleScope.launch {
                    val node = Ferry.awaitNode() ?: return@launch
                    withContext(Dispatchers.IO) { runCatching { node.sendEvent(peer, FfiEvent.CommandListRequest) } }
                }
            }) { Text("Refresh") }
        }
    }
}
