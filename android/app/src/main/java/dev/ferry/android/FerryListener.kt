package dev.ferry.android

import android.app.Notification
import android.app.PendingIntent
import android.app.RemoteInput
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.res.Resources
import android.media.MediaMetadata
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.provider.Telephony
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import androidx.core.app.NotificationManagerCompat
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiMediaCmd
import dev.ferry.core.FfiNotifButton
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Notification mirroring and media sessions both need notification access. The system binds
 * this whenever access is granted; what it forwards is gated by [Grants]. Callbacks run on main.
 */
class FerryListener : NotificationListenerService() {
    private val main = Handler(Looper.getMainLooper())
    // Key -> what the Macs were last sent: removals go only for these, and an identical re-post (apps
    // re-notify on every sync or progress tick) isn't sent again.
    private val forwarded = HashMap<String, FfiEvent.Notification>()
    private var sessions: MediaSessionManager? = null
    private var top: MediaController? = null
    private var lastPlaying: FfiEvent? = null
    private var mediaPending = false
    private val labels = HashMap<String, String>() // package -> app label
    private var lastChatMs = 0L // the last hidden chat message sent on

    private val component get() = ComponentName(this, FerryListener::class.java)

    override fun onListenerConnected() {
        instance = this
        sessions = getSystemService(MediaSessionManager::class.java)
        try {
            sessions?.addOnActiveSessionsChangedListener(sessionsChanged, component)
            pick(sessions?.getActiveSessions(component).orEmpty())
        } catch (e: SecurityException) {
            Log.w(TAG, "media sessions unavailable", e)
        }
    }

    override fun onListenerDisconnected() {
        sessions?.removeOnActiveSessionsChangedListener(sessionsChanged)
        top?.unregisterCallback(mediaCallback)
        top = null
        if (instance === this) instance = null
    }

    override fun onDestroy() {
        onListenerDisconnected()
        super.onDestroy()
    }

    // --- notifications → Mac ---

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        if (Grant.NOTIFICATIONS !in Grants) return
        val n = sbn.notification
        val (title, text) = words(n)
        if (!shouldForward(sbn.packageName, packageName, n.flags, title, text)) return
        val buttons = n.actions.orEmpty().mapIndexed { i, a ->
            FfiNotifButton(i.toString(), a.title?.toString().orEmpty(), a.remoteInputs.orEmpty().any { it.allowFreeFormInput })
        }
        val e = FfiEvent.Notification(sbn.key, label(sbn.packageName), sbn.packageName, title, text, buttons)
        if (text == HIDDEN && sbn.packageName == Telephony.Sms.getDefaultSmsPackage(this) && Grants.allowed(this, Grant.MESSAGES)) {
            unhide(e, sbn.postTime)
        } else {
            forward(e)
        }
    }

    /** A notification's title and text. */
    private fun words(n: Notification): Pair<String, String> {
        val text = n.extras.getCharSequence(Notification.EXTRA_BIG_TEXT) ?: n.extras.getCharSequence(Notification.EXTRA_TEXT)
        return n.extras.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty() to text?.toString().orEmpty()
    }

    private fun forward(e: FfiEvent.Notification) {
        if (forwarded.put(e.key, e) != e) Outbox.broadcast(e)
    }

    /** Android 15+ hides messages with a code from notification listeners; with SMS access Ferry reads the message itself. */
    private fun unhide(e: FfiEvent.Notification, postedMs: Long) {
        Ferry.scope.launch(Dispatchers.IO) {
            var found: Sms.Arrived? = null
            for (i in 0 until 4) { // the messaging app may store it just after notifying
                if (i > 0) delay(1_000)
                found = runCatching { Sms.newestSince(applicationContext, postedMs - HIDDEN_WINDOW_MS) }
                    .onFailure { Log.w(PHONE_TAG, "hidden message", it) }.getOrNull()
                if (found != null) break
            }
            val chat = found?.chat
            Log.w(PHONE_TAG, "hidden message: ${if (found == null) "not found" else if (chat == null) "sms" else "chat"}")
            main.post {
                when {
                    found == null -> forward(e)
                    chat == null -> {} // an SMS: SmsReceiver sends it, with its code
                    chat.dateMs != lastChatMs -> { // the messaging app re-posts the same message
                        lastChatMs = chat.dateMs
                        val code = Codes.of(chat)
                        if (code != null) Outbox.broadcast(code) else forward(e.copy(title = chat.name.ifEmpty { chat.address }, text = chat.body))
                    }
                }
            }
        }
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        if (forwarded.remove(sbn.key) != null && Grant.NOTIFICATIONS in Grants) Outbox.broadcast(FfiEvent.NotificationRemoved(sbn.key))
    }

    /**
     * From the Mac: dismiss, or press button [buttonId] (an index into `actions`), with reply text for RemoteInputs.
     * Only for notifications computers are shown: the ones that stay on the phone can't be pressed from there either.
     */
    fun act(e: FfiEvent.NotificationAction) {
        val sbn = getActiveNotifications(arrayOf(e.key))?.firstOrNull() ?: return
        val (title, text) = words(sbn.notification)
        if (!shouldForward(sbn.packageName, packageName, sbn.notification.flags, title, text)) return
        if (e.dismiss) return cancelNotification(e.key)
        val action = sbn.notification.actions?.getOrNull(e.buttonId.toIntOrNull() ?: return) ?: return
        try {
            val inputs = action.remoteInputs.orEmpty()
            if (inputs.isNotEmpty() && e.replyText.isNotEmpty()) {
                val fill = Intent()
                val results = Bundle().apply { inputs.forEach { putCharSequence(it.resultKey, e.replyText) } }
                RemoteInput.addResultsToIntent(inputs, fill, results)
                action.actionIntent.send(this, 0, fill)
            } else {
                action.actionIntent.send()
            }
        } catch (ex: PendingIntent.CanceledException) {
            Log.w(TAG, "notification action is gone", ex)
        }
    }

    /**
     * After a read on the Mac: cancels [pkg]'s (the messaging app's) notifications for the conversation
     * with [address], matched by title. The texts stay unread in that app; this is all Android allows us.
     */
    fun cancelConversation(pkg: String, name: String, address: String) {
        val hits = runCatching { activeNotifications.orEmpty() }.getOrDefault(emptyArray()).filter { sbn ->
            val e = sbn.notification.extras
            val titles = listOfNotNull(e.getCharSequence(Notification.EXTRA_TITLE), e.getCharSequence(Notification.EXTRA_CONVERSATION_TITLE))
            sbn.packageName == pkg && sbn.notification.flags and Notification.FLAG_GROUP_SUMMARY == 0 &&
                isConversation(titles.map { it.toString() }, name, address)
        }
        hits.forEach { cancelNotification(it.key) }
        Log.w(PHONE_TAG, "cancelled ${hits.size} messaging notification(s) read on a Mac")
    }

    // --- media sessions ---

    private val sessionsChanged = MediaSessionManager.OnActiveSessionsChangedListener { pick(it.orEmpty()) }

    private val mediaCallback = object : MediaController.Callback() {
        override fun onPlaybackStateChanged(state: PlaybackState?) = scheduleNowPlaying()
        override fun onMetadataChanged(metadata: MediaMetadata?) = scheduleNowPlaying()
        override fun onSessionDestroyed() = pick(runCatching { sessions?.getActiveSessions(component) }.getOrNull().orEmpty())
    }

    /** Watches the playing session, else the top one (the list is in priority order). */
    private fun pick(list: List<MediaController>) {
        val next = list.firstOrNull { it.playbackState?.state == PlaybackState.STATE_PLAYING } ?: list.firstOrNull()
        if (next?.sessionToken != top?.sessionToken) {
            top?.unregisterCallback(mediaCallback)
            top = next
            next?.registerCallback(mediaCallback, main)
        }
        scheduleNowPlaying()
    }

    /** At most one NowPlaying a second. */
    private fun scheduleNowPlaying() {
        if (mediaPending) return
        mediaPending = true
        main.postDelayed({
            mediaPending = false
            pushNowPlaying()
        }, 1_000)
    }

    private fun pushNowPlaying() {
        if (Grant.MEDIA !in Grants) return
        val c = top
        val meta = c?.metadata
        val state = c?.playbackState
        val e = if (c == null || meta == null) {
            CLEARED
        } else {
            FfiEvent.NowPlaying(
                true,
                label(c.packageName),
                meta.getString(MediaMetadata.METADATA_KEY_TITLE).orEmpty(),
                (meta.getString(MediaMetadata.METADATA_KEY_ARTIST) ?: meta.getString(MediaMetadata.METADATA_KEY_ALBUM_ARTIST)).orEmpty(),
                state?.state == PlaybackState.STATE_PLAYING,
            )
        }
        if (e == lastPlaying) return
        lastPlaying = e
        Outbox.broadcast(e)
    }

    /** Media grant just turned on: tell the Macs what's playing now. */
    fun refreshMedia() {
        lastPlaying = null
        scheduleNowPlaying()
    }

    fun media(cmd: FfiMediaCmd) {
        val c = top ?: return
        val t = c.transportControls
        when (cmd) {
            FfiMediaCmd.PLAY_PAUSE -> if (c.playbackState?.state == PlaybackState.STATE_PLAYING) t.pause() else t.play()
            FfiMediaCmd.NEXT -> t.skipToNext()
            FfiMediaCmd.PREVIOUS -> t.skipToPrevious()
        }
    }

    private fun label(pkg: String): String = labels.getOrPut(pkg) {
        try {
            packageManager.getApplicationLabel(packageManager.getApplicationInfo(pkg, 0)).toString()
        } catch (e: Exception) {
            pkg // not visible to us (see <queries> in the manifest)
        }
    }

    companion object {
        private const val HIDDEN_WINDOW_MS = 120_000L

        /** What Android 15+ shows listeners in place of a sensitive text, in the phone's language; null on older ones. */
        private val HIDDEN: String? by lazy {
            val r = Resources.getSystem()
            r.getIdentifier("redacted_notification_message", "string", "android").takeIf { it != 0 }?.let(r::getString)
        }

        /** The connected listener (main thread only); null without notification access. */
        var instance: FerryListener? = null

        val CLEARED = FfiEvent.NowPlaying(false, "", "", "", false)

        private const val SKIP = Notification.FLAG_ONGOING_EVENT or Notification.FLAG_FOREGROUND_SERVICE or
            Notification.FLAG_GROUP_SUMMARY or Notification.FLAG_LOCAL_ONLY

        /** Ours, ongoing/foreground-service, group summaries, local-only and empty ones stay on the phone. */
        fun shouldForward(pkg: String, ownPkg: String, flags: Int, title: String, text: String): Boolean =
            pkg != ownPkg && flags and SKIP == 0 && (title.isNotBlank() || text.isNotBlank())

        /** A messaging notification titled with the contact's name or number. */
        fun isConversation(titles: List<String>, name: String, address: String) = titles.any { t ->
            (name.isNotBlank() && t.trim().equals(name.trim(), ignoreCase = true)) || (address.isNotBlank() && Sms.sameNumber(t, address))
        }

        fun enabled(ctx: Context) = ctx.packageName in NotificationManagerCompat.getEnabledListenerPackages(ctx)

        fun openSettings(ctx: Context) = ctx.startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
    }
}
