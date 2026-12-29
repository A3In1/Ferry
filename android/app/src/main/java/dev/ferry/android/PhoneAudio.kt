package dev.ferry.android

import android.annotation.SuppressLint
import android.app.Activity
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import dev.ferry.core.AudioFeed
import dev.ferry.core.FfiAudioSource
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Phone audio on a computer (Sound, off by default): what this phone plays, heard on a paired
 * computer. Android's AudioPlaybackCapture takes the sound of apps that allow it (most music and
 * video apps; never calls), after the person allows it in Android's own capture prompt, each
 * session. The samples go out as 48 kHz stereo 16-bit PCM in 10 ms chunks, from a mediaProjection
 * foreground service with its own notification.
 */
object PhoneAudio : FfiAudioSource {
    private const val TAG = "FerryAudio"
    const val NOTIF_ID = 412
    private const val ASK_ID = 413
    /** How long the computer's request waits for the person's answer (the core waits 60 s). */
    private const val ASK_SECONDS = 55L

    private var ctx: Context? = null
    @Volatile private var pending: Pending? = null
    @Volatile private var running: Capture? = null

    private class Pending(val peer: String, val rate: Int, val channels: Int, val feed: AudioFeed) {
        val done = CountDownLatch(1)
        @Volatile var answer: String = "Sharing the phone's sound wasn't allowed on the phone"
    }

    /** Called when the grant, the microphone permission or the paired devices change, and at node start. */
    fun apply(context: Context) {
        ctx = context.applicationContext
        val node = Ferry.node.value ?: return
        val on = Grants.allowed(context, Grant.SOUND)
        node.setAudioSource(if (on) this else null)
        node.setAudioPeers(if (on) Ferry.allowedPeers(Grant.SOUND) else emptyList())
    }

    /** From the core, off the network task: asks the person, then waits for their answer. */
    override fun start(peerId: String, sampleRate: UInt, channels: UByte, feed: AudioFeed): String {
        val c = ctx ?: return "Open Ferry on the phone"
        if (!Grants.allowed(c, Grant.SOUND)) return "Sound isn't allowed on the phone"
        if (!Grants.allowedFor(c, peerId, Grant.SOUND)) return "This computer isn't switched on under Sound on the phone"
        if (running != null || pending != null) return "The phone's sound is already playing on a computer"
        val p = Pending(Ferry.peerName(peerId), sampleRate.toInt().coerceIn(8000, 48000), channels.toInt().coerceIn(1, 2), feed)
        pending = p
        ask(c, p.peer)
        val answered = p.done.await(ASK_SECONDS, TimeUnit.SECONDS)
        c.getSystemService(NotificationManager::class.java).cancel(ASK_ID)
        pending = null
        return if (answered) p.answer else "Nobody answered on the phone. Unlock it and try again."
    }

    @Synchronized
    override fun stop() {
        running?.close()
        running = null
        ctx?.let { it.stopService(Intent(it, AudioForegroundService::class.java)) }
    }

    /** Opens the consent screen, or (when Android doesn't let a background app do that) a notification that does. */
    private fun ask(c: Context, peer: String) {
        val intent = Intent(c, SoundConsentActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        runCatching { c.startActivity(intent) }.onFailure { Log.i(TAG, "consent screen not opened directly: $it") }
        val pi = PendingIntent.getActivity(c, ASK_ID, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val n = NotificationCompat.Builder(c, Notifs.CH_ASK)
            .setSmallIcon(R.drawable.ic_ferry)
            .setContentTitle("Play this phone's sound on $peer?")
            .setContentText("Tap to choose. Android asks before anything is shared.")
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setAutoCancel(true)
            .setContentIntent(pi)
            .build()
        runCatching { c.getSystemService(NotificationManager::class.java).notify(ASK_ID, n) }
    }

    /** The consent screen's answer. `data` null = the person said no. */
    internal fun answered(c: Context, data: Intent?) {
        val p = pending ?: return
        if (data == null) {
            p.answer = "Sharing the phone's sound wasn't allowed on the phone"
            p.done.countDown()
            return
        }
        // Android 14+: the mediaProjection service must be running before the projection is taken
        val started = runCatching {
            c.startForegroundService(Intent(c, AudioForegroundService::class.java).putExtra("peer", p.peer))
        }
        if (started.isFailure) {
            Log.w(TAG, "sound service refused: ${started.exceptionOrNull()}")
            p.answer = "Open Ferry on the phone to share its sound"
            p.done.countDown()
            return
        }
        // the service needs a moment to be in the foreground; take the projection on the main thread after it
        Handler(Looper.getMainLooper()).postDelayed({
            p.answer = try {
                val mpm = c.getSystemService(MediaProjectionManager::class.java)
                val projection = mpm.getMediaProjection(Activity.RESULT_OK, data)
                    ?: throw IllegalStateException("no projection")
                synchronized(this) { running = Capture(projection, p.rate, p.channels, p.feed).also { it.begin() } }
                ""
            } catch (e: Exception) {
                Log.w(TAG, "sound capture failed: $e")
                stop()
                when (e) {
                    is SecurityException -> "Microphone permission is off on the phone (Android needs it to share sound)"
                    else -> "The phone couldn't share its sound"
                }
            }
            p.done.countDown()
        }, 300)
    }

    /** One 10 ms chunk in bytes, for this format. */
    fun chunkBytes(rate: Int, channels: Int) = rate / 100 * channels * 2

    private class Capture(
        private val projection: MediaProjection,
        private val rate: Int,
        private val channels: Int,
        private val feed: AudioFeed,
    ) {
        @Volatile private var open = true
        private var record: AudioRecord? = null
        private var thread: Thread? = null

        @SuppressLint("MissingPermission") // Grants.allowed checked RECORD_AUDIO
        fun begin() {
            projection.registerCallback(object : MediaProjection.Callback() {
                // the person ended sharing from Android's own controls: the computer is told
                override fun onStop() {
                    if (open) feed.finish()
                    PhoneAudio.stop()
                }
            }, Handler(Looper.getMainLooper()))
            val config = AudioPlaybackCaptureConfiguration.Builder(projection)
                .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                .addMatchingUsage(AudioAttributes.USAGE_GAME)
                .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                .build()
            val mask = if (channels == 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
            val format = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(rate)
                .setChannelMask(mask)
                .build()
            val bytes = chunkBytes(rate, channels)
            val min = AudioRecord.getMinBufferSize(rate, mask, AudioFormat.ENCODING_PCM_16BIT).coerceAtLeast(bytes)
            val r = AudioRecord.Builder()
                .setAudioFormat(format)
                .setBufferSizeInBytes(min * 4)
                .setAudioPlaybackCaptureConfig(config)
                .build()
            record = r
            r.startRecording()
            feed.format(rate.toUInt(), channels.toUByte())
            thread = Thread({
                val buf = ByteArray(bytes)
                val t0 = SystemClock.elapsedRealtimeNanos()
                while (open) {
                    var got = 0
                    while (open && got < bytes) {
                        val n = r.read(buf, got, bytes - got)
                        if (n <= 0) break
                        got += n
                    }
                    if (!open || got <= 0) break
                    val pts = ((SystemClock.elapsedRealtimeNanos() - t0) / 1000).toULong()
                    if (!feed.chunk(pts, buf.copyOf(got))) break
                }
            }, "ferry-audio").also { it.start() }
        }

        fun close() {
            open = false
            runCatching { record?.stop() }
            thread?.join(500)
            runCatching { record?.release() }
            runCatching { projection.stop() }
        }
    }
}

/** Shows Android's capture prompt and passes the answer on, then closes. */
class SoundConsentActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) return
        val mpm = getSystemService(MediaProjectionManager::class.java)
        runCatching { startActivityForResult(mpm.createScreenCaptureIntent(), 1) }
            .onFailure { PhoneAudio.answered(this, null); finish() }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        PhoneAudio.answered(applicationContext, if (resultCode == RESULT_OK) data else null)
        finish()
    }
}

/** Keeps the capture going with the screen locked, and shows that the phone's sound is shared. */
class AudioForegroundService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val who = intent?.getStringExtra("peer") ?: "A computer"
        val n: Notification = NotificationCompat.Builder(this, Notifs.CH_ASK)
            .setSmallIcon(R.drawable.ic_ferry)
            .setContentTitle("This phone's sound is playing on $who")
            .setContentText("Turn off Sound in Ferry, or stop sharing in Android, to end it.")
            .setOngoing(true)
            .setContentIntent(Notifs.openApp(this))
            .build()
        val type = if (Build.VERSION.SDK_INT >= 29) ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION else 0
        ServiceCompat.startForeground(this, PhoneAudio.NOTIF_ID, n, type)
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        getSystemService(NotificationManager::class.java).cancel(PhoneAudio.NOTIF_ID)
        super.onDestroy()
    }
}
