package dev.ferry.android

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.os.Bundle
import android.provider.Settings
import android.util.Log
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.core.app.NotificationCompat
import androidx.core.content.edit
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiPeer
import dev.ferry.core.hotspotDetailsProblem
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch

/**
 * Instant hotspot, the phone's side. Android lets no app switch the hotspot on (that needs a
 * system permission), so: the person types the hotspot's name and password here once (Android
 * doesn't let apps read them either), picks the computers that may join, and when one of them
 * has no internet it asks, and this phone shows a notification that opens the hotspot setting.
 *
 * The password is sealed with the Android Keystore like Ferry's own keys; it goes only to the
 * computers switched on here, over their paired connection, and is withdrawn when one is switched
 * off. Everything starts off.
 */
object Hotspot {
    private const val PEERS = "hotspot_peers"
    private const val ENTRY = "hotspot"
    private var prefs: SharedPreferences? = null

    /** Computers that may join this phone's hotspot. */
    val allowed = MutableStateFlow<Set<String>>(emptySet())

    /** The saved hotspot name ("" = none); the password stays sealed. */
    val name = MutableStateFlow("")

    fun init(ctx: Context) {
        val p = ctx.getSharedPreferences("grants", Context.MODE_PRIVATE)
        prefs = p
        allowed.value = p.getStringSet(PEERS, emptySet()).orEmpty().toSet()
        name.value = load(ctx)?.first.orEmpty()
        // A computer that comes into reach gets the details again (it may have missed them).
        Ferry.scope.launch {
            var linked = emptySet<String>()
            combine(Ferry.nearby, Ferry.usb, Ferry.ble) { n, u, b -> n + u + setOfNotNull(b) }.collect { now ->
                val fresh = now - linked
                linked = now
                fresh.filter { it in allowed.value }.forEach { send(ctx, it) }
            }
        }
    }

    /** "name\npassword" with the name's length first, so either may hold any character. */
    fun encode(ssid: String, password: String): ByteArray = "${ssid.length}:$ssid$password".toByteArray()

    fun decode(b: ByteArray): Pair<String, String>? {
        val s = String(b)
        val colon = s.indexOf(':').takeIf { it > 0 } ?: return null
        val n = s.substring(0, colon).toIntOrNull() ?: return null
        val rest = s.substring(colon + 1)
        if (n < 0 || n > rest.length) return null
        return rest.substring(0, n) to rest.substring(n)
    }

    private fun load(ctx: Context): Pair<String, String>? = try {
        Keys.store(ctx).get(ENTRY)?.let(::decode)
    } catch (e: Exception) {
        Log.w(FILES_TAG, "hotspot details unreadable: ${e.message}")
        null
    }

    /** Saves the hotspot's name and password; returns why they can't be used, or null. */
    fun save(ctx: Context, ssid: String, password: String): String? {
        hotspotDetailsProblem(ssid, password)?.let { return it }
        try {
            Keys.store(ctx).put(ENTRY, encode(ssid, password))
        } catch (e: Exception) {
            Log.w(FILES_TAG, "hotspot details not saved: ${e.message}")
            return "Couldn't save the hotspot here. Try again."
        }
        name.value = ssid
        allowed.value.forEach { send(ctx, it) }
        return null
    }

    /** Forgets the details here and on every computer that had them. */
    fun clear(ctx: Context) {
        try {
            Keys.store(ctx).delete(ENTRY)
        } catch (e: Exception) {
            Log.w(FILES_TAG, "hotspot details not deleted: ${e.message}")
        }
        name.value = ""
        allowed.value.forEach { Outbox.send(it, FfiEvent.HotspotDetails("", "")) }
    }

    fun set(ctx: Context, peerId: String, on: Boolean) {
        val s = if (on) allowed.value + peerId else allowed.value - peerId
        prefs?.edit { putStringSet(PEERS, s) }
        allowed.value = s
        if (on) send(ctx, peerId) else Outbox.send(peerId, FfiEvent.HotspotDetails("", ""))
    }

    /** A computer was forgotten. */
    fun forget(peerId: String) {
        val s = allowed.value - peerId
        prefs?.edit { putStringSet(PEERS, s) }
        allowed.value = s
    }

    private fun send(ctx: Context, peerId: String) {
        val (ssid, password) = load(ctx) ?: return
        Outbox.send(peerId, FfiEvent.HotspotDetails(ssid, password))
    }

    /** True when [peerId] may ask: switched on here and details saved. */
    fun mayAsk(peerId: String, allowed: Set<String>, hasDetails: Boolean) = hasDetails && peerId in allowed

    /** A computer has no internet and asks for the hotspot. */
    fun fromComputer(ctx: Context, peerId: String, from: String, automatic: Boolean) {
        if (!mayAsk(peerId, allowed.value, name.value.isNotEmpty())) return
        Log.w(FILES_TAG, "hotspot asked, automatic=$automatic")
        val open = Intent(ctx, HotspotActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        Notifs.post(
            ctx,
            Notifs.ID_HOTSPOT,
            Notifs.builder(ctx, Notifs.CH_ASK, "$from has no internet")
                .setContentText("Tap to turn on your hotspot “${name.value}” so it can join.")
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setContentIntent(Notifs.activity(ctx, Notifs.ID_HOTSPOT, open))
                .setAutoCancel(true)
                .build(),
        )
    }

    /** Opens the hotspot setting: the tethering screen where the system has one, else network settings. */
    fun openSettings(ctx: Context) {
        val tries = listOf(
            Intent().setClassName("com.android.settings", "com.android.settings.TetherSettings"),
            Intent("android.settings.TETHER_SETTINGS"),
            Intent(Settings.ACTION_WIRELESS_SETTINGS),
        )
        for (i in tries) {
            try {
                ctx.startActivity(i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                return
            } catch (_: ActivityNotFoundException) {
            } catch (_: SecurityException) {
            }
        }
    }
}

/** From the notification: opens the hotspot setting and closes (a notification may not start another app's screen through a receiver). */
class HotspotActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Hotspot.openSettings(this)
        finish()
    }
}

/** The Instant hotspot section's content: the hotspot's name and password, and which computers may join. */
@Composable
fun HotspotSettings(peers: List<FfiPeer>, allowed: Set<String>, saved: String) {
    val ctx = LocalContext.current
    var ssid by remember(saved) { mutableStateOf(saved) }
    var password by remember { mutableStateOf("") }
    var problem by remember { mutableStateOf<String?>(null) }
    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(
            if (saved.isEmpty()) "Type your hotspot's name and password as they are in Android's hotspot settings."
            else "Saved: “$saved”. Type the password again to change it.",
            style = MaterialTheme.typography.bodyMedium,
        )
        OutlinedTextField(ssid, { ssid = it }, label = { Text("Hotspot name") }, singleLine = true, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(
            password, { password = it }, label = { Text("Hotspot password") }, singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
            modifier = Modifier.fillMaxWidth(),
        )
        problem?.let { Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall) }
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = {
                problem = Hotspot.save(ctx, ssid.trim(), password)
                if (problem == null) password = ""
            }) { Text("Save") }
            TextButton(onClick = { Hotspot.openSettings(ctx) }) { Text("Open hotspot settings") }
            if (saved.isNotEmpty()) TextButton(onClick = { Hotspot.clear(ctx) }) { Text("Forget") }
        }
    }
    if (saved.isNotEmpty()) peers.forEach { p ->
        val on = p.id in allowed
        ListItem(
            headlineContent = { Text(p.name) },
            supportingContent = { Text(if (on) "Can join your hotspot and ask you to turn it on" else "Can't join your hotspot") },
            trailingContent = { Switch(checked = on, onCheckedChange = null) },
            modifier = Modifier.toggleable(on, role = Role.Switch) { Hotspot.set(ctx, p.id, it) },
            colors = ListItemDefaults.colors(containerColor = Color.Transparent),
        )
    }
}
