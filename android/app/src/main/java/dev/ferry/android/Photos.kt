package dev.ferry.android

import android.Manifest
import android.content.ContentUris
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ColorMatrix
import android.graphics.ColorMatrixColorFilter
import android.graphics.Paint
import android.graphics.pdf.PdfDocument
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import android.util.Log
import android.util.Size
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Row
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.content.edit
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiPhoto
import dev.ferry.core.photoListLen
import dev.ferry.core.photoPreviewMaxBytes
import dev.ferry.core.photoPreviewPx
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream

/**
 * Photos and scans from the phone. A computer switched on here may list this phone's recent
 * photos (small previews), copy the ones the person picks, and ask for a photo or a document scan
 * that the person takes here: Ferry shows a notification, the person takes it, and it goes to that
 * computer as an ordinary file transfer. Everything starts off, per computer.
 */
object Photos {
    private const val PEERS = "photos_peers"
    private var prefs: SharedPreferences? = null
    val allowed = MutableStateFlow<Set<String>>(emptySet())

    const val NOT_ALLOWED = "Allow this computer under Photos and scans in Ferry on the phone"
    const val NO_ACCESS = "Allow photo access for Ferry on the phone"

    fun init(ctx: Context) {
        val p = ctx.getSharedPreferences("grants", Context.MODE_PRIVATE)
        prefs = p
        allowed.value = p.getStringSet(PEERS, emptySet()).orEmpty().toSet()
    }

    fun set(peerId: String, on: Boolean) {
        val s = if (on) allowed.value + peerId else allowed.value - peerId
        prefs?.edit { putStringSet(PEERS, s) }
        allowed.value = s
    }

    /** Android's permission for reading photos on this version. */
    val readPermission: String
        get() = if (Build.VERSION.SDK_INT >= 33) Manifest.permission.READ_MEDIA_IMAGES else Manifest.permission.READ_EXTERNAL_STORAGE

    /** Full access, or on 14+ the photos the person picked. */
    fun canRead(ctx: Context) = ctx.granted(readPermission) ||
        (Build.VERSION.SDK_INT >= 34 && ctx.granted(Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED))

    /** Why [peerId] can't see photos, or null when it can. */
    fun refusal(peerAllowed: Boolean, access: Boolean): String? = when {
        !peerAllowed -> NOT_ALLOWED
        !access -> NO_ACCESS
        else -> null
    }

    /** A MediaStore id the computer sent back: digits only. */
    fun parseId(id: String): Long? = id.takeIf { it.isNotEmpty() && it.length <= 19 && it.all(Char::isDigit) }?.toLongOrNull()

    fun onList(ctx: Context, peerId: String, limit: UInt) = Ferry.scope.launch(Dispatchers.IO) {
        refusal(peerId in allowed.value, canRead(ctx))?.let {
            Outbox.send(peerId, FfiEvent.PhotoList(emptyList(), it))
            return@launch
        }
        val n = photoListLen(limit).toInt()
        val photos = mutableListOf<FfiPhoto>()
        val cols = arrayOf(
            MediaStore.Images.Media._ID, MediaStore.Images.Media.DISPLAY_NAME,
            MediaStore.Images.Media.DATE_TAKEN, MediaStore.Images.Media.SIZE,
        )
        val args = Bundle().apply {
            putStringArray(android.content.ContentResolver.QUERY_ARG_SORT_COLUMNS, arrayOf(MediaStore.Images.Media.DATE_ADDED))
            putInt(android.content.ContentResolver.QUERY_ARG_SORT_DIRECTION, android.content.ContentResolver.QUERY_SORT_DIRECTION_DESCENDING)
            putInt(android.content.ContentResolver.QUERY_ARG_LIMIT, n)
        }
        try {
            ctx.contentResolver.query(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, cols, args, null)?.use { c ->
                while (c.moveToNext() && photos.size < n) {
                    val id = c.getLong(0)
                    val uri = ContentUris.withAppendedId(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, id)
                    photos += FfiPhoto(
                        id = id.toString(),
                        name = c.getString(1) ?: "photo.jpg",
                        takenMs = c.getLong(2),
                        size = c.getLong(3).coerceAtLeast(0).toULong(),
                        preview = preview(ctx, uri),
                    )
                }
            }
        } catch (e: Exception) {
            Log.w(FILES_TAG, "photo list failed: ${e.text()}")
        }
        Log.w(FILES_TAG, "photo list: ${photos.size}")
        Outbox.send(peerId, FfiEvent.PhotoList(photos, ""))
    }

    /** A small JPEG of [uri] within the core's limits, or empty. */
    private fun preview(ctx: Context, uri: Uri): ByteArray = try {
        val px = photoPreviewPx().toInt()
        val bmp = ctx.contentResolver.loadThumbnail(uri, Size(px, px), null)
        val max = photoPreviewMaxBytes().toInt()
        listOf(70, 50, 30).firstNotNullOfOrNull { q ->
            ByteArrayOutputStream().also { bmp.compress(Bitmap.CompressFormat.JPEG, q, it) }.toByteArray().takeIf { it.size <= max }
        } ?: ByteArray(0)
    } catch (e: Exception) {
        ByteArray(0)
    }

    fun onGet(ctx: Context, peerId: String, ids: List<String>) = Ferry.scope.launch(Dispatchers.IO) {
        if (refusal(peerId in allowed.value, canRead(ctx)) != null) return@launch
        val peer = Ferry.peers.value.firstOrNull { it.id == peerId } ?: return@launch
        val sources = ids.take(photoListLen(0u).toInt()).mapNotNull(::parseId).mapNotNull { id ->
            val uri = ContentUris.withAppendedId(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, id)
            runCatching {
                val name = ctx.contentResolver.query(uri, arrayOf(MediaStore.Images.Media.DISPLAY_NAME), null, null, null)
                    ?.use { if (it.moveToFirst()) it.getString(0) else null }
                val pfd = ctx.contentResolver.openFileDescriptor(uri, "r") ?: return@runCatching null
                Source(pfd, name ?: "photo.jpg")
            }.getOrNull()
        }
        Log.w(FILES_TAG, "photo get ${ids.size}: sending ${sources.size}")
        if (sources.isNotEmpty()) Ferry.send(ctx, peer, sources)
    }

    /** A computer asks for a photo or a scan; the person takes it (or not) here. */
    fun onCapture(ctx: Context, peerId: String, from: String, scan: Boolean, id: String, name: String) {
        if (peerId !in allowed.value) return Outbox.send(peerId, FfiEvent.CaptureResult(id, false, NOT_ALLOWED))
        val open = Intent(ctx, CaptureActivity::class.java)
            .putExtra(CaptureActivity.PEER, peerId).putExtra(CaptureActivity.ID, id)
            .putExtra(CaptureActivity.NAME, name).putExtra(CaptureActivity.SCAN, scan)
        if (Ferry.uiVisible > 0) return ctx.startActivity(open.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        val what = if (scan) "Scan a document" else "Take a photo"
        Notifs.post(
            ctx,
            Notifs.ID_CAPTURE,
            Notifs.builder(ctx, Notifs.CH_ASK, "$what for $from")
                .setContentText("Tap to open the camera. It goes to $from when you're done.")
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setContentIntent(Notifs.activity(ctx, Notifs.ID_CAPTURE, open))
                .setAutoCancel(true)
                .build(),
        )
    }

    /** The photos as a PDF, one page each, greyscale with more contrast so text reads like a scan. */
    fun scanToPdf(photos: List<File>, out: File) {
        val grey = ColorMatrix().apply { setSaturation(0f) }
        val contrast = 1.4f
        val shift = (-0.5f * contrast + 0.5f) * 255f + 20f
        grey.postConcat(ColorMatrix(floatArrayOf(contrast, 0f, 0f, 0f, shift, 0f, contrast, 0f, 0f, shift, 0f, 0f, contrast, 0f, shift, 0f, 0f, 0f, 1f, 0f)))
        val paint = Paint().apply { colorFilter = ColorMatrixColorFilter(grey) }
        val bitmaps = mutableListOf<Bitmap>() // the PDF reads them when it is written
        val doc = PdfDocument()
        try {
            photos.forEachIndexed { i, photo ->
                val opts = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeFile(photo.path, opts)
                val sample = sampleSize(opts.outWidth, opts.outHeight, 2200)
                val bmp = BitmapFactory.decodeFile(photo.path, BitmapFactory.Options().apply { inSampleSize = sample })
                    ?: throw IllegalStateException("can't read page ${i + 1}")
                bitmaps += bmp
                val page = doc.startPage(PdfDocument.PageInfo.Builder(bmp.width, bmp.height, i + 1).create())
                page.canvas.drawBitmap(bmp, 0f, 0f, paint)
                doc.finishPage(page)
            }
            FileOutputStream(out).use(doc::writeTo)
        } finally {
            doc.close()
            bitmaps.forEach(Bitmap::recycle)
        }
    }

    /** The power of two that brings the longer side to at most [max] pixels. */
    fun sampleSize(w: Int, h: Int, max: Int): Int {
        var s = 1
        while (maxOf(w, h) / s > max) s *= 2
        return s
    }
}

/** Takes the photo, or the pages of the scan, a computer asked for, sends it, and closes. */
class CaptureActivity : ComponentActivity() {
    companion object {
        const val PEER = "dev.ferry.android.capture.PEER"
        const val ID = "dev.ferry.android.capture.ID"
        const val NAME = "dev.ferry.android.capture.NAME"
        const val SCAN = "dev.ferry.android.capture.SCAN"
        private const val DIR = "dir"
        private const val PAGES = "pages"
        private const val ASKING = "asking"

        // shortcut: every page is in memory (up to about 20 MB each) until the PDF is written; write it page by page for longer scans
        const val MAX_PAGES = 20
    }

    private lateinit var peerId: String
    private lateinit var id: String
    private lateinit var name: String
    private var scan = false
    private lateinit var dir: File

    /** Pages taken so far; the camera writes the next one. */
    private var pages by mutableIntStateOf(0)
    private var asking by mutableStateOf(false)

    private fun page(i: Int) = File(dir, "page-$i.jpg")

    private val camera = registerForActivityResult(ActivityResultContracts.RequestPermission()) { ok ->
        if (ok) take() else done(false, "Ferry wasn't allowed to use the camera")
    }
    private val picture = registerForActivityResult(ActivityResultContracts.TakePicture()) { ok ->
        if (ok && page(pages).length() > 0) pages++
        when {
            pages == 0 -> done(false, "Cancelled on the phone")
            scan -> asking = true // leaving the camera keeps the pages taken before
            else -> send()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        peerId = intent.getStringExtra(PEER).orEmpty()
        id = intent.getStringExtra(ID).orEmpty()
        name = intent.getStringExtra(NAME).orEmpty()
        scan = intent.getBooleanExtra(SCAN, false)
        if (peerId !in Photos.allowed.value) return done(false, Photos.NOT_ALLOWED)
        val now = System.currentTimeMillis()
        val captures = File(cacheDir, "captures")
        // A folder of its own, so a new scan can't change one that is still being sent.
        dir = File(captures, savedInstanceState?.getString(DIR) ?: "$now").apply { mkdirs() }
        pages = savedInstanceState?.getInt(PAGES) ?: 0
        asking = savedInstanceState?.getBoolean(ASKING) ?: false
        if (scan) setContent { FerryTheme { if (asking) NextPage() } }
        if (savedInstanceState != null) return // the camera's result comes back to the launchers
        captures.listFiles()?.filter { it.lastModified() < now - 3_600_000 }?.forEach { it.deleteRecursively() }
        // An app that lists the camera permission must hold it to use the camera app.
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) take()
        else camera.launch(Manifest.permission.CAMERA)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        if (!::dir.isInitialized) return
        outState.putString(DIR, dir.name)
        outState.putInt(PAGES, pages)
        outState.putBoolean(ASKING, asking)
    }

    @Composable
    private fun NextPage() = AlertDialog(
        onDismissRequest = {}, // an explicit answer only, so a stray tap can't lose the pages
        title = { Text(if (pages == 1) "1 page scanned" else "$pages pages scanned") },
        text = { Text(if (pages < MAX_PAGES) "Add another page, or send the scan as one PDF." else "That's the most one scan can hold.") },
        confirmButton = { TextButton(onClick = { asking = false; send() }) { Text("Send") } },
        dismissButton = {
            Row {
                TextButton(onClick = { asking = false; done(false, "Cancelled on the phone") }) { Text("Cancel") }
                if (pages < MAX_PAGES) TextButton(onClick = { asking = false; take() }) { Text("Add page") }
            }
        },
    )

    private fun take() {
        val shot = page(pages)
        shot.delete()
        val uri = FileProvider.getUriForFile(this, "$packageName.captures", shot)
        try {
            picture.launch(uri)
        } catch (e: Exception) {
            done(false, "This phone has no camera app")
        }
    }

    private fun send() {
        val app = applicationContext
        val peer = Ferry.peers.value.firstOrNull { it.id == peerId } ?: return done(false, "")
        Ferry.scope.launch(Dispatchers.IO) {
            try {
                val file = if (scan) File(dir, "scan.pdf").also { Photos.scanToPdf(List(pages, ::page), it) } else page(0)
                val pfd = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
                launch(Dispatchers.Main) {
                    Ferry.send(app, peer, listOf(Source(pfd, name)))
                    Outbox.send(peerId, FfiEvent.CaptureResult(id, true, ""))
                }
            } catch (e: Exception) {
                Log.w(FILES_TAG, "capture failed: ${e.text()}")
                Outbox.send(peerId, FfiEvent.CaptureResult(id, false, "The phone couldn't make the ${if (scan) "scan" else "photo"}"))
            }
        }
        finish()
    }

    private fun done(ok: Boolean, detail: String) {
        if (peerId.isNotEmpty() && id.isNotEmpty()) Outbox.send(peerId, FfiEvent.CaptureResult(id, ok, detail))
        finish()
    }
}
