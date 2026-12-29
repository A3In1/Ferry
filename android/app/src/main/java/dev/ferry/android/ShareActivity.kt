package dev.ferry.android

import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.core.content.IntentCompat
import androidx.lifecycle.lifecycleScope
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiPeer
import kotlinx.coroutines.launch

/** Share-sheet target ("Send to Mac"): pick a paired Mac, hand the files to the core, close. */
class ShareActivity : ComponentActivity() {
    private var sending = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val all = sharedUris(intent)
        val uris = all.filter { acceptable(it.scheme, it.authority, packageName) }
        if (uris.size < all.size) {
            Ferry.toast(this, "Ferry sends only files an app shares, not files from a path")
            if (uris.isEmpty()) return finish()
        }
        if (uris.isEmpty()) {
            shareText(intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString())
            finish()
            return
        }
        FerryService.start(this) // we're visible, so this is allowed
        setContent {
            FerryTheme {
                PeerPicker(uris.size, onDismiss = ::finish) { send(it, uris) }
            }
        }
    }

    private fun send(peer: FfiPeer, uris: List<Uri>) {
        if (sending) return
        sending = true
        lifecycleScope.launch {
            // Opens while we still hold the share's URI grant.
            Ferry.sendPicked(this@ShareActivity, peer, uris)
            finish()
        }
    }

    /** Shared text: a lone web URL goes as a Link (opens on the Mac), anything else as Clipboard. */
    private fun shareText(text: String?) {
        if (intent.action != Intent.ACTION_SEND || text.isNullOrBlank()) return Ferry.toast(this, "There's nothing to send")
        val url = Links.sharedUrl(text)
        val (grant, event) = if (url != null) Grant.LINKS to FfiEvent.Link(url) else Grant.CLIPBOARD to Clip.item(text, sensitive = false)
        if (grant !in Grants) return Ferry.toast(this, "Turn on ${grant.label} in Ferry to send this")
        Ferry.sendEvent(this, event, if (url != null) "Link sent to your computer" else "Text sent to your computer's clipboard")
    }

    companion object {
        /**
         * Only content the sharing app hands over (content://, its grant). Not file:// paths or
         * Ferry's own files: Ferry would open those with its own access, which the app that
         * started this screen may not have (Ferry's keys folder, contacts).
         */
        fun acceptable(scheme: String?, authority: String?, ownPackage: String): Boolean =
            scheme.equals("content", ignoreCase = true) &&
                !authority.isNullOrEmpty() &&
                authority.split(';').none { it == ownPackage || it.startsWith("$ownPackage.") }
    }

    private fun sharedUris(intent: Intent): List<Uri> = when (intent.action) {
        Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
        Intent.ACTION_SEND_MULTIPLE -> IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        else -> emptyList()
    }
}
