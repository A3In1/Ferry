package dev.ferry.android

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.util.Log
import android.util.Range
import android.view.Surface
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import dev.ferry.core.CameraFeed
import dev.ferry.core.FfiCameraSource

/**
 * P11.1, phone: this phone's camera on a paired computer (Camera, off by default per the grant).
 * Camera2 into the hardware encoder (H.264, or HEVC when asked and present), sent on the media
 * channel. It runs in a camera foreground service, so it keeps going when the screen locks, and
 * Android's own camera indicator stays on while it does. Starting it needs Ferry on screen on
 * newer Androids; when that's refused the computer is told to open Ferry on the phone.
 */
object PhoneCamera : FfiCameraSource {
    private const val TAG = "FerryCamera"
    const val NOTIF_ID = 411

    private var ctx: Context? = null
    private var running: Running? = null

    /** Called when the grant, the camera permission or the paired devices change, and at node start. */
    fun apply(context: Context) {
        ctx = context.applicationContext
        val node = Ferry.node.value ?: return
        val on = Grants.allowed(context, Grant.CAMERA)
        node.setCameraSource(if (on) this else null)
        node.setCameraPeers(if (on) Ferry.allowedPeers(Grant.CAMERA) else emptyList())
    }

    @Synchronized
    override fun start(peerId: String, lens: UByte, width: UShort, height: UShort, fps: UByte, codec: UByte, feed: CameraFeed): String {
        val c = ctx ?: return "Open Ferry on the phone"
        if (!Grants.allowed(c, Grant.CAMERA)) return "Camera isn't allowed on the phone"
        if (!Grants.allowedFor(c, peerId, Grant.CAMERA)) return "This computer isn't switched on under Camera on the phone"
        if (running != null) return "The phone's camera is already in use by Ferry"
        val req = Request(lens.toInt(), width.toInt(), height.toInt(), fps.toInt().coerceIn(1, 60), codec.toInt())
        // the foreground service first: without it Android stops the camera when the screen locks
        val started = runCatching {
            c.startForegroundService(Intent(c, CameraForegroundService::class.java).putExtra("peer", Ferry.peerName(peerId)))
        }
        if (started.isFailure) {
            Log.w(TAG, "camera service refused: ${started.exceptionOrNull()}")
            return "Open Ferry on the phone to start its camera"
        }
        return try {
            running = Running(c, req, feed).also { it.open() }
            ""
        } catch (e: Exception) {
            Log.w(TAG, "camera start failed: $e")
            stop()
            when (e) {
                is SecurityException -> "Camera permission is off on the phone"
                else -> "The phone's camera couldn't start (it may be in use by another app)"
            }
        }
    }

    @Synchronized
    override fun stop() {
        running?.close()
        running = null
        ctx?.let { it.stopService(Intent(it, CameraForegroundService::class.java)) }
    }

    override fun keyframe() {
        running?.keyframe()
    }

    data class Request(val lens: Int, val width: Int, val height: Int, val fps: Int, val codec: Int)

    /** The camera's output size closest to what the computer asked for (by area, then shape). */
    fun pickSize(sizes: List<Pair<Int, Int>>, w: Int, h: Int): Pair<Int, Int>? {
        val want = w.toLong() * h
        val shape = maxOf(w, h).toDouble() / minOf(w, h).coerceAtLeast(1)
        return sizes.filter { it.first % 16 == 0 && it.second % 2 == 0 && it.first <= 3840 }
            .minByOrNull { (sw, sh) ->
                val s = maxOf(sw, sh).toDouble() / minOf(sw, sh).coerceAtLeast(1)
                Math.abs(sw.toLong() * sh - want).toDouble() / want + Math.abs(s - shape) * 2
            }
    }

    /**
     * The exposure range for [fps]: the slowest upper bound that reaches it, then the lowest lower bound,
     * so in a dim room the camera may expose for longer instead of sending a black picture.
     */
    fun pickFps(ranges: List<Pair<Int, Int>>, fps: Int): Pair<Int, Int>? =
        ranges.filter { it.second >= fps }.minWithOrNull(compareBy({ it.second }, { it.first })) ?: ranges.maxByOrNull { it.second }

    /** Which camera: 0 back, 1 front, 2 external (falls back to any). */
    fun pickCamera(cm: CameraManager, lens: Int): String? {
        val facing = when (lens) {
            1 -> CameraCharacteristics.LENS_FACING_FRONT
            2 -> CameraCharacteristics.LENS_FACING_EXTERNAL
            else -> CameraCharacteristics.LENS_FACING_BACK
        }
        return cm.cameraIdList.firstOrNull { cm.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == facing }
            ?: cm.cameraIdList.firstOrNull()
    }

    private class Running(private val ctx: Context, private val req: Request, private val feed: CameraFeed) {
        private val thread = HandlerThread("ferry-camera").also { it.start() }
        private val handler = Handler(thread.looper)
        private var device: CameraDevice? = null
        private var session: CameraCaptureSession? = null
        private var codec: MediaCodec? = null
        private var surface: Surface? = null
        @Volatile private var closed = false

        @SuppressLint("MissingPermission") // checked by Grants.allowed before start
        fun open() {
            val cm = ctx.getSystemService(CameraManager::class.java)
            val id = pickCamera(cm, req.lens) ?: throw IllegalStateException("no camera")
            val chars = cm.getCameraCharacteristics(id)
            val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)!!
            val sizes = map.getOutputSizes(MediaCodec::class.java).map { it.width to it.height }
            val (w, h) = pickSize(sizes, req.width, req.height) ?: (1280 to 720)
            val rotation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 0
            val hevc = req.codec == 2 && hasEncoder(MediaFormat.MIMETYPE_VIDEO_HEVC)
            val mime = if (hevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
            val format = MediaFormat.createVideoFormat(mime, w, h).apply {
                setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                setInteger(MediaFormat.KEY_BIT_RATE, (w * h * req.fps / 8).coerceIn(1_000_000, 12_000_000))
                setInteger(MediaFormat.KEY_FRAME_RATE, req.fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
                if (Build.VERSION.SDK_INT >= 30) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            val c = MediaCodec.createEncoderByType(mime)
            codec = c
            c.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val input = c.createInputSurface()
            surface = input
            c.start()
            feed.header(if (hevc) 2u else 1u, w.toUShort(), h.toUShort(), req.fps.toUByte(), rotation.toUShort())
            Thread({ drain(c) }, "ferry-camera-out").start()

            val fpsRange = chars.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
                ?.let { r -> pickFps(r.map { it.lower to it.upper }, req.fps) }?.let { (lo, hi) -> Range(lo, hi) } ?: Range(req.fps, req.fps)
            cm.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onOpened(d: CameraDevice) {
                    if (closed) return d.close()
                    device = d
                    @Suppress("DEPRECATION") // the executor-based overload needs API 28; this one works everywhere
                    d.createCaptureSession(listOf(input), object : CameraCaptureSession.StateCallback() {
                        override fun onConfigured(s: CameraCaptureSession) {
                            if (closed) return s.close()
                            session = s
                            val r = d.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                                addTarget(input)
                                set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, fpsRange)
                                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO)
                            }.build()
                            runCatching { s.setRepeatingRequest(r, null, handler) }
                        }

                        override fun onConfigureFailed(s: CameraCaptureSession) = ended("The phone's camera couldn't start")
                    }, handler)
                }

                override fun onDisconnected(d: CameraDevice) = ended("Another app on the phone took the camera")
                override fun onError(d: CameraDevice, error: Int) = ended("The phone's camera stopped (error $error)")
            }, handler)
        }

        private fun hasEncoder(mime: String) =
            android.media.MediaCodecList(android.media.MediaCodecList.REGULAR_CODECS).codecInfos
                .any { it.isEncoder && it.supportedTypes.any { t -> t.equals(mime, true) } }

        private fun ended(why: String) {
            Log.w(TAG, "camera ended: $why")
            if (!closed) feed.finish(why) // ends the session and tells the computer
            PhoneCamera.stop()
        }

        private fun drain(c: MediaCodec) {
            val info = MediaCodec.BufferInfo()
            try {
                while (!closed) {
                    val i = c.dequeueOutputBuffer(info, 100_000)
                    if (i < 0) continue
                    val buf = c.getOutputBuffer(i)
                    if (buf != null && info.size > 0) {
                        var flags = 0
                        if (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0) flags = flags or 1
                        if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) flags = flags or 2
                        val bytes = ByteArray(info.size)
                        buf.position(info.offset); buf.get(bytes)
                        if (!feed.frame(info.presentationTimeUs.toULong(), flags.toUByte(), bytes)) {
                            c.releaseOutputBuffer(i, false)
                            break
                        }
                    }
                    c.releaseOutputBuffer(i, false)
                }
            } catch (e: IllegalStateException) {
                // the codec was released by close()
            }
            if (!closed) ended("The phone's video encoder stopped") // no-op for the computer if it ended the session
        }

        fun keyframe() {
            runCatching { codec?.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) }) }
        }

        fun close() {
            closed = true
            runCatching { session?.close() }
            runCatching { device?.close() }
            runCatching { codec?.stop() }
            runCatching { codec?.release() }
            runCatching { surface?.release() }
            thread.quitSafely()
        }
    }
}

/** Keeps the camera running with the screen locked; its notification says who is using it. */
class CameraForegroundService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val who = intent?.getStringExtra("peer") ?: "A computer"
        val n: Notification = NotificationCompat.Builder(this, Notifs.CH_ASK)
            .setSmallIcon(R.drawable.ic_ferry)
            .setContentTitle("$who is using this phone's camera")
            .setContentText("Turn off Camera in Ferry to stop it.")
            .setOngoing(true)
            .setContentIntent(Notifs.openApp(this))
            .build()
        val type = if (Build.VERSION.SDK_INT >= 30) ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA else 0
        ServiceCompat.startForeground(this, PhoneCamera.NOTIF_ID, n, type)
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        getSystemService(NotificationManager::class.java).cancel(PhoneCamera.NOTIF_ID)
        super.onDestroy()
    }
}
