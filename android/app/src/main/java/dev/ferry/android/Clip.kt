package dev.ferry.android

import android.app.Activity
import android.app.PendingIntent
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.util.Log
import android.service.quicksettings.TileService
import dev.ferry.core.FfiClipRep
import dev.ferry.core.FfiEvent
import java.security.SecureRandom

private const val CLIP_TAG = "FerryClip"

// ClipDescription.EXTRA_IS_SENSITIVE (API 33); older Androids ignore it
private const val EXTRA_IS_SENSITIVE = "android.content.extra.IS_SENSITIVE"

object Clip {
    /** Last text the Mac put on our clipboard, so sending it back is skipped. */
    @Volatile private var fromMac: String? = null

    fun fromMac(ctx: Context, text: String) = put(ctx, text, sensitive = false, expireS = 0)

    /** P8.3: the text form of a copied item; a sensitive one is hidden from the clipboard preview and
     * keyboards' history, and cleared [ClipboardItem.expireS] later if it is still there. */
    fun fromComputer(ctx: Context, e: FfiEvent.ClipboardItem) {
        val text = e.reps.firstOrNull { it.mime.startsWith("text/plain") }?.data?.toString(Charsets.UTF_8) ?: return
        put(ctx, text, e.sensitive, e.expireS.toInt())
    }

    /** A code from a text on this phone never comes back here; a code only lands on the computer. */
    private fun put(ctx: Context, text: String, sensitive: Boolean, expireS: Int) {
        fromMac = text
        val clip = ClipData.newPlainText(if (sensitive) "" else "From your computer", text)
        if (sensitive) clip.description.extras = PersistableBundle().apply { putBoolean(EXTRA_IS_SENSITIVE, true) }
        val cm = ctx.getSystemService(ClipboardManager::class.java)
        cm.setPrimaryClip(clip)
        if (expireS > 0) Handler(Looper.getMainLooper()).postDelayed({ clearIf(ctx, text) }, expireS * 1000L)
    }

    /** Clears the clipboard only if it still holds [text] (the user may have copied something else). */
    private fun clearIf(ctx: Context, text: String) {
        val cm = ctx.getSystemService(ClipboardManager::class.java)
        // Reading needs focus; the description (no text) is readable, so compare what we can.
        val still = runCatching { cm.primaryClip?.getItemAt(0)?.text?.toString() }.getOrNull()
        if (still == null && fromMac != text) return
        if (still != null && still != text) return
        runCatching { cm.clearPrimaryClip() }
        if (fromMac == text) fromMac = null
    }

    /** The item a computer receives: text, marked sensitive when the copying app said so. */
    fun item(text: String, sensitive: Boolean): FfiEvent.ClipboardItem = FfiEvent.ClipboardItem(
        ByteArray(16).also { SecureRandom().nextBytes(it) },
        listOf(FfiClipRep("text/plain;charset=utf-8", text.toByteArray(Charsets.UTF_8))),
        sensitive,
        if (sensitive) 60u else 0u,
    )

    /** From a visible activity: sends [text] to the Macs if the grant allows, and toasts the outcome. */
    fun send(ctx: Context, text: String?, sensitive: Boolean = false) {
        val why = when {
            Grant.CLIPBOARD !in Grants -> "Turn on Clipboard in Ferry first"
            text.isNullOrEmpty() -> "The clipboard is empty"
            text == fromMac -> "That text came from your Mac, so it's already there"
            else -> null
        }
        Log.w(CLIP_TAG, "send clipboard: ${why ?: "ok"}")
        if (why != null) return Ferry.toast(ctx, why)
        Ferry.sendEvent(ctx, item(text ?: return, sensitive), "Clipboard sent to your computer")
    }

    const val EXTRA_SEND = "dev.ferry.android.SEND_CLIPBOARD"

    /** First clipboard item as text; only works while one of our windows has focus. */
    fun read(ctx: Context): String? = ctx.getSystemService(ClipboardManager::class.java).primaryClip
        ?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(ctx)?.toString()?.takeIf { it.isNotEmpty() }

    /** The copying app marked the clip sensitive (password managers do). */
    fun isSensitive(ctx: Context): Boolean = ctx.getSystemService(ClipboardManager::class.java).primaryClipDescription
        ?.extras?.getBoolean(EXTRA_IS_SENSITIVE, false) == true

    fun openIntent(ctx: Context) = Intent(ctx, ClipActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    /** For the notification button: the main screen (some OEMs, e.g. vivo, block invisible activities
     * started from notifications), which reads the clipboard on focus and steps back. */
    fun pendingIntent(ctx: Context): PendingIntent = Notifs.activity(
        ctx, 1,
        Intent(ctx, MainActivity::class.java).putExtra(EXTRA_SEND, true)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP),
    )
}

/**
 * Invisible activity that reads the clipboard: Android 10+ only lets the focused app read it,
 * so this waits for window focus, sends, and closes.
 */
class ClipActivity : Activity() {
    private var done = false

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        Log.w(CLIP_TAG, "clip activity focus=$hasFocus")
        if (!hasFocus || isFinishing || done) return
        done = true
        // Some OEM builds grant clipboard access a moment after focus: retry once if empty.
        val text = Clip.read(this)
        if (text != null) finishWith(text) else window.decorView.postDelayed({ finishWith(Clip.read(this)) }, 300)
    }

    private fun finishWith(text: String?) {
        Log.w(CLIP_TAG, "clip activity read ${text?.length ?: -1} chars")
        Clip.send(this, text, Clip.isSensitive(this))
        finish()
    }
}

/** Quick Settings tile: "Send clipboard". */
class ClipTile : TileService() {
    override fun onClick() {
        if (Build.VERSION.SDK_INT >= 34) {
            startActivityAndCollapse(Clip.pendingIntent(this))
        } else {
            @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
            startActivityAndCollapse(Clip.openIntent(this))
        }
    }
}
