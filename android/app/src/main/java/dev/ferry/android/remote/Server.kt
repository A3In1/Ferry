package dev.ferry.android.remote

import android.graphics.Rect
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.net.LocalServerSocket
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.EOFException
import java.io.OutputStream
import java.nio.ByteBuffer

/**
 * P10.2: the remote-phone server. The computer starts it over adb as the shell user
 * (`CLASSPATH=<this APK> app_process / dev.ferry.android.remote.Server …`, scrcpy's approach), so
 * it runs only while a developer-mode session is open, never as part of the app. It mirrors the
 * screen into the media frame format (core/src/media.rs) on the first socket and injects the
 * viewer's input (core/src/remote.rs `Control`) from the second. It ends when either socket closes.
 */
object Server {
    private const val TAG = "FerryRemote"

    @JvmStatic
    fun main(args: Array<String>) {
        val opts = args.associate { it.substringBefore('=') to it.substringAfter('=', "") }
        val maxSize = opts["max_size"]?.toIntOrNull() ?: 1920
        val bitrate = opts["bitrate"]?.toIntOrNull() ?: 8_000_000
        val fps = opts["fps"]?.toIntOrNull() ?: 60
        val screenOff = opts["screen_off"] == "1"
        Looper.prepareMainLooper()

        val listener = LocalServerSocket(opts["socket"] ?: "ferry_remote")
        val video = listener.accept().also { it.outputStream.write("FMF1".toByteArray()) }
        val control = listener.accept().also { it.outputStream.write("FRC1".toByteArray()) }
        listener.close()

        val display = Displays.info()
        val input = Input(display.width, display.height)
        input.key(KeyEvent.KEYCODE_WAKEUP, true, 0)
        input.key(KeyEvent.KEYCODE_WAKEUP, false, 0)
        val encoder = Encoder(display, maxSize, bitrate, fps)
        if (screenOff) Power.screen(false)
        val controlThread = Thread {
            try {
                Controls(DataInputStream(control.inputStream), input, encoder).run()
            } catch (_: EOFException) {
            } catch (e: Exception) {
                System.err.println("$TAG control: $e")
            } finally {
                encoder.stop()
            }
        }
        controlThread.start()
        try {
            encoder.run(video.outputStream)
        } catch (e: Exception) {
            System.err.println("$TAG video: $e")
        } finally {
            Power.screen(true)
            runCatching { control.close() }
            runCatching { video.close() }
        }
        System.exit(0)
    }
}

/** The main display's size and rotation, from the display service (hidden API, read by reflection). */
data class DisplayInfo(val width: Int, val height: Int, val rotation: Int, val layerStack: Int)

object Displays {
    fun service(name: String): IBinder =
        Class.forName("android.os.ServiceManager").getMethod("getService", String::class.java).invoke(null, name) as IBinder

    fun info(): DisplayInfo {
        val stub = Class.forName("android.hardware.display.IDisplayManager\$Stub")
        val dm = stub.getMethod("asInterface", IBinder::class.java).invoke(null, service("display"))!!
        val info = dm.javaClass.getMethod("getDisplayInfo", Int::class.javaPrimitiveType).invoke(dm, 0)!!
        val c = info.javaClass
        return DisplayInfo(
            c.getField("logicalWidth").getInt(info),
            c.getField("logicalHeight").getInt(info),
            c.getField("rotation").getInt(info),
            runCatching { c.getField("layerStack").getInt(info) }.getOrDefault(0),
        )
    }

    /** Mirrors display 0 onto `surface`; the returned closer releases it. */
    fun mirror(d: DisplayInfo, surface: Surface, w: Int, h: Int): () -> Unit {
        if (Build.VERSION.SDK_INT >= 34) {
            runCatching {
                val m = android.hardware.display.DisplayManager::class.java.getMethod(
                    "createVirtualDisplay", String::class.java, Int::class.javaPrimitiveType,
                    Int::class.javaPrimitiveType, Int::class.javaPrimitiveType, Surface::class.java,
                )
                val vd = m.invoke(null, "ferry", w, h, 0, surface) as android.hardware.display.VirtualDisplay
                return { vd.release() }
            }
        }
        // older Androids: a SurfaceControl display showing the main layer stack
        val sc = Class.forName("android.view.SurfaceControl")
        val token = sc.getMethod("createDisplay", String::class.java, Boolean::class.javaPrimitiveType)
            .invoke(null, "ferry", false) as IBinder
        sc.getMethod("openTransaction").invoke(null)
        try {
            sc.getMethod("setDisplaySurface", IBinder::class.java, Surface::class.java).invoke(null, token, surface)
            sc.getMethod("setDisplayProjection", IBinder::class.java, Int::class.javaPrimitiveType, Rect::class.java, Rect::class.java)
                .invoke(null, token, 0, Rect(0, 0, d.width, d.height), Rect(0, 0, w, h))
            sc.getMethod("setDisplayLayerStack", IBinder::class.java, Int::class.javaPrimitiveType).invoke(null, token, d.layerStack)
        } finally {
            sc.getMethod("closeTransaction").invoke(null)
        }
        return { runCatching { sc.getMethod("destroyDisplay", IBinder::class.java).invoke(null, token) } }
    }
}

/** H.264 from the screen into media frame records (core/src/media.rs). */
class Encoder(private val d: DisplayInfo, maxSize: Int, private val bitrate: Int, private val fps: Int) {
    private val w: Int
    private val h: Int
    @Volatile private var codec: MediaCodec? = null
    @Volatile private var stopped = false

    init {
        // scale the long side to maxSize, keeping both sides multiples of 8 (encoders want that)
        val scale = if (maxSize > 0) minOf(1.0, maxSize.toDouble() / maxOf(d.width, d.height)) else 1.0
        w = ((d.width * scale).toInt() / 8) * 8
        h = ((d.height * scale).toInt() / 8) * 8
    }

    fun requestKeyframe() {
        codec?.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
    }

    fun stop() {
        stopped = true
        runCatching { codec?.signalEndOfInputStream() }
    }

    fun run(out: OutputStream) {
        val o = DataOutputStream(out.buffered(64 * 1024))
        // header: kind 0, codec 1 (H.264), width, height, fps, rotation
        o.writeByte(0); o.writeByte(1); o.writeShort(w); o.writeShort(h); o.writeByte(fps); o.writeShort(0)
        o.flush()
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 10)
            // a still screen still sends a frame now and then, so a new viewer isn't blank
            setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000)
            if (Build.VERSION.SDK_INT >= 30) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        val c = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        codec = c
        c.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val surface = c.createInputSurface()
        val release = Displays.mirror(d, surface, w, h)
        c.start()
        val info = MediaCodec.BufferInfo()
        try {
            while (!stopped) {
                val i = c.dequeueOutputBuffer(info, 100_000)
                if (i < 0) continue
                val buf: ByteBuffer = c.getOutputBuffer(i)!!
                val eos = info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0
                if (info.size > 0) {
                    var flags = 0
                    if (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0) flags = flags or 1
                    if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) flags = flags or 2
                    val bytes = ByteArray(info.size)
                    buf.position(info.offset); buf.get(bytes)
                    o.writeByte(1); o.writeInt(bytes.size); o.writeLong(info.presentationTimeUs); o.writeByte(flags)
                    o.write(bytes)
                    o.flush()
                }
                c.releaseOutputBuffer(i, false)
                if (eos) break
            }
        } finally {
            release()
            runCatching { c.stop() }
            c.release()
            surface.release()
        }
    }
}

/** Injects input as the shell user (InputManager, hidden API, by reflection). */
class Input(private val width: Int, private val height: Int) {
    private val manager: Any
    private val inject: java.lang.reflect.Method
    private var downTime = 0L
    private val chars: KeyCharacterMap = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD)

    init {
        val cls = if (Build.VERSION.SDK_INT >= 34) Class.forName("android.hardware.input.InputManagerGlobal")
        else android.hardware.input.InputManager::class.java
        manager = cls.getMethod("getInstance").invoke(null)!!
        inject = manager.javaClass.getMethod("injectInputEvent", InputEvent::class.java, Int::class.javaPrimitiveType)
    }

    private fun send(e: InputEvent) {
        runCatching { inject.invoke(manager, e, 0) } // 0: async, like a real device
    }

    fun touch(action: Int, x: Float, y: Float) {
        val now = SystemClock.uptimeMillis()
        val a = when (action) {
            0 -> { downTime = now; MotionEvent.ACTION_DOWN }
            1 -> MotionEvent.ACTION_UP
            else -> MotionEvent.ACTION_MOVE
        }
        val e = MotionEvent.obtain(downTime, now, a, x.coerceIn(0f, 1f) * width, y.coerceIn(0f, 1f) * height, 0)
        e.source = InputDevice.SOURCE_TOUCHSCREEN
        send(e)
        e.recycle()
    }

    fun key(code: Int, down: Boolean, meta: Int) {
        val now = SystemClock.uptimeMillis()
        send(KeyEvent(now, now, if (down) KeyEvent.ACTION_DOWN else KeyEvent.ACTION_UP, code, 0, meta,
            KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD))
    }

    fun text(s: String) {
        chars.getEvents(s.toCharArray())?.forEach(::send)
    }

    fun scroll(x: Float, y: Float, dx: Float, dy: Float) {
        val now = SystemClock.uptimeMillis()
        val props = arrayOf(MotionEvent.PointerProperties().apply { id = 0; toolType = MotionEvent.TOOL_TYPE_MOUSE })
        val coords = arrayOf(MotionEvent.PointerCoords().apply {
            this.x = x.coerceIn(0f, 1f) * width
            this.y = y.coerceIn(0f, 1f) * height
            setAxisValue(MotionEvent.AXIS_VSCROLL, dy)
            setAxisValue(MotionEvent.AXIS_HSCROLL, dx)
        })
        val e = MotionEvent.obtain(now, now, MotionEvent.ACTION_SCROLL, 1, props, coords, 0, 0, 1f, 1f, 0, 0,
            InputDevice.SOURCE_MOUSE, 0)
        send(e)
        e.recycle()
    }
}

/** The phone's own screen on or off while the video keeps going (best effort; hidden API). */
object Power {
    fun screen(on: Boolean) {
        runCatching {
            val sc = Class.forName("android.view.SurfaceControl")
            val token = runCatching { sc.getMethod("getInternalDisplayToken").invoke(null) }.getOrNull()
                ?: return
            sc.getMethod("setDisplayPowerMode", IBinder::class.java, Int::class.javaPrimitiveType)
                .invoke(null, token, if (on) 2 else 0) // POWER_MODE_NORMAL / OFF
        }
    }
}

/** Reads the viewer's input (core/src/remote.rs `Control`): u8 type, u32 length, payload. */
class Controls(private val i: DataInputStream, private val input: Input, private val encoder: Encoder) {
    fun run() {
        val magic = ByteArray(4)
        i.readFully(magic)
        require(String(magic) == "FRC1") { "not a control stream" }
        while (true) {
            val type = i.readUnsignedByte()
            val len = i.readInt()
            require(len in 0..(1 shl 20)) { "control message of $len bytes" }
            val p = ByteArray(len).also(i::readFully)
            val b = ByteBuffer.wrap(p)
            when (type) {
                1 -> if (len >= 9) input.touch(b.get().toInt(), b.float, b.float)
                2 -> if (len >= 7) input.key(b.short.toInt() and 0xffff, b.get().toInt() != 0, b.int)
                3 -> if (len >= 16) input.scroll(b.float, b.float, b.float, b.float)
                4 -> input.text(String(p, Charsets.UTF_8))
                5 -> if (len >= 1) {
                    val code = when (p[0].toInt()) {
                        0 -> KeyEvent.KEYCODE_BACK
                        1 -> KeyEvent.KEYCODE_HOME
                        2 -> KeyEvent.KEYCODE_APP_SWITCH
                        else -> KeyEvent.KEYCODE_POWER
                    }
                    input.key(code, true, 0); input.key(code, false, 0)
                }
                6 -> if (len >= 1) Power.screen(p[0].toInt() != 0)
                7 -> encoder.requestKeyframe()
                else -> {} // newer message: skip
            }
        }
    }
}
