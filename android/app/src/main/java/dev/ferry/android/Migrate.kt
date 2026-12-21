package dev.ferry.android

import android.content.ContentProviderOperation
import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.CalendarContract
import android.provider.ContactsContract
import android.provider.MediaStore
import android.util.Log
import dev.ferry.core.FfiCalEvent
import dev.ferry.core.FfiContact
import dev.ferry.core.FfiEvent
import dev.ferry.core.FfiLabeled
import dev.ferry.core.FfiMigrateImporter
import dev.ferry.core.FfiMigrateItem
import dev.ferry.core.FfiMigrateMoved
import dev.ferry.core.FfiMigrateSkipped
import dev.ferry.core.FerryNode
import dev.ferry.core.migrateReadIcs
import dev.ferry.core.migrateReadVcards
import dev.ferry.core.migrateStandardSkips
import dev.ferry.core.migrateWriteIcs
import dev.ferry.core.migrateWriteVcards
import java.io.File
import java.util.TimeZone

/**
 * P12, Android: new-phone mode. The old phone exports photos and videos (originals, with the date
 * taken), contacts (one vCard) and calendars (one iCalendar file) in small chunks and sends them as
 * new-phone batches; a stopped run resumes where it was. The new phone imports each file into
 * MediaStore, ContactsContract and CalendarContract. Messages, call history and app data stay with
 * the official tools (Transfer to Android, Move to iOS), and the report says so.
 */
object Migrate {
    private const val TAG = "FerryMigrate"
    const val CHUNK = 40

    enum class Category(val key: String, val label: String) {
        PHOTOS("photos", "Photos"), VIDEOS("videos", "Videos"), CONTACTS("contacts", "Contacts"),
        CALENDARS("calendars", "Calendars"),
    }

    data class Count(val category: Category, val count: Int, val bytes: Long)

    data class Media(val id: Long, val name: String, val size: Long, val takenMs: Long)

    // ---- old phone ----

    fun media(ctx: Context, video: Boolean): List<Media> {
        val uri = if (video) MediaStore.Video.Media.EXTERNAL_CONTENT_URI else MediaStore.Images.Media.EXTERNAL_CONTENT_URI
        val cols = arrayOf(
            MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.SIZE,
            MediaStore.MediaColumns.DATE_TAKEN, MediaStore.MediaColumns.DATE_MODIFIED,
        )
        val out = mutableListOf<Media>()
        runCatching {
            ctx.contentResolver.query(uri, cols, null, null, "${MediaStore.MediaColumns.DATE_TAKEN} ASC")?.use { c ->
                while (c.moveToNext()) {
                    val taken = c.getLong(3).takeIf { it > 0 } ?: (c.getLong(4) * 1000)
                    out += Media(c.getLong(0), c.getString(1) ?: "item-${c.getLong(0)}", c.getLong(2), taken)
                }
            }
        }.onFailure { Log.w(TAG, "media query: $it") }
        return out
    }

    fun contacts(ctx: Context): List<FfiContact> {
        val byId = linkedMapOf<Long, FfiContact>()
        val cols = arrayOf(
            ContactsContract.Data.CONTACT_ID, ContactsContract.Data.MIMETYPE,
            ContactsContract.Data.DATA1, ContactsContract.Data.DATA2, ContactsContract.Data.DATA3,
            ContactsContract.Data.DATA4, ContactsContract.Data.DISPLAY_NAME,
        )
        runCatching {
            ctx.contentResolver.query(ContactsContract.Data.CONTENT_URI, cols, null, null, null)?.use { c ->
                while (c.moveToNext()) {
                    val id = c.getLong(0)
                    val cur = byId[id] ?: FfiContact("", "", c.getString(6) ?: "", emptyList(), emptyList(), "", "", "")
                    val d1 = c.getString(2) ?: ""
                    byId[id] = when (c.getString(1)) {
                        ContactsContract.CommonDataKinds.StructuredName.CONTENT_ITEM_TYPE ->
                            cur.copy(given = c.getString(3) ?: "", family = c.getString(4) ?: "")
                        ContactsContract.CommonDataKinds.Phone.CONTENT_ITEM_TYPE ->
                            cur.copy(phones = cur.phones + FfiLabeled(phoneLabel(c.getInt(3)), d1))
                        ContactsContract.CommonDataKinds.Email.CONTENT_ITEM_TYPE ->
                            cur.copy(emails = cur.emails + FfiLabeled(emailLabel(c.getInt(3)), d1))
                        ContactsContract.CommonDataKinds.Organization.CONTENT_ITEM_TYPE -> cur.copy(org = d1)
                        ContactsContract.CommonDataKinds.Note.CONTENT_ITEM_TYPE -> cur.copy(note = d1)
                        ContactsContract.CommonDataKinds.Event.CONTENT_ITEM_TYPE ->
                            if (c.getInt(3) == ContactsContract.CommonDataKinds.Event.TYPE_BIRTHDAY) cur.copy(birthday = d1) else cur
                        else -> cur
                    }
                }
            }
        }.onFailure { Log.w(TAG, "contacts query: $it") }
        return byId.values.toList()
    }

    private fun phoneLabel(t: Int) = when (t) {
        ContactsContract.CommonDataKinds.Phone.TYPE_MOBILE -> "mobile"
        ContactsContract.CommonDataKinds.Phone.TYPE_HOME -> "home"
        ContactsContract.CommonDataKinds.Phone.TYPE_WORK -> "work"
        else -> "other"
    }

    private fun emailLabel(t: Int) = when (t) {
        ContactsContract.CommonDataKinds.Email.TYPE_HOME -> "home"
        ContactsContract.CommonDataKinds.Email.TYPE_WORK -> "work"
        else -> "other"
    }

    fun events(ctx: Context): List<FfiCalEvent> {
        val cols = arrayOf(
            CalendarContract.Events._ID, CalendarContract.Events.TITLE, CalendarContract.Events.DTSTART,
            CalendarContract.Events.DTEND, CalendarContract.Events.ALL_DAY, CalendarContract.Events.EVENT_LOCATION,
            CalendarContract.Events.DESCRIPTION, CalendarContract.Events.RRULE, CalendarContract.Events.CALENDAR_DISPLAY_NAME,
            CalendarContract.Events.DURATION,
        )
        val out = mutableListOf<FfiCalEvent>()
        runCatching {
            ctx.contentResolver.query(CalendarContract.Events.CONTENT_URI, cols, "${CalendarContract.Events.DELETED} = 0", null, null)?.use { c ->
                while (c.moveToNext()) {
                    val start = c.getLong(2)
                    val allDay = c.getInt(4) == 1
                    val end = if (c.isNull(3)) start + durationMs(c.getString(9), allDay) else c.getLong(3)
                    out += FfiCalEvent(
                        "android-${c.getLong(0)}", c.getString(1) ?: "", start, end, allDay, c.getString(5) ?: "",
                        c.getString(6) ?: "", repeatOf(c.getString(7)), c.getString(8) ?: "",
                    )
                }
            }
        }.onFailure { Log.w(TAG, "calendar query: $it") }
        return out
    }

    /** RFC 5545 durations as Android stores them for repeating events ("P1D", "PT3600S"). */
    fun durationMs(d: String?, allDay: Boolean): Long {
        val s = d ?: return if (allDay) 86_400_000 else 3_600_000
        val m = Regex("P(?:(\\d+)W)?(?:(\\d+)D)?(?:T(?:(\\d+)H)?(?:(\\d+)M)?(?:(\\d+)S)?)?").matchEntire(s) ?: return 3_600_000
        val (w, dd, h, mi, se) = m.destructured
        fun n(x: String) = x.toLongOrNull() ?: 0
        return ((n(w) * 7 + n(dd)) * 86_400 + n(h) * 3600 + n(mi) * 60 + n(se)) * 1000
    }

    fun repeatOf(rrule: String?): String =
        rrule?.split(';')?.firstNotNullOfOrNull { it.removePrefix("FREQ=").takeIf { f -> f != it } }
            ?.takeIf { it in setOf("DAILY", "WEEKLY", "MONTHLY", "YEARLY") } ?: ""

    fun inventory(ctx: Context): List<Count> {
        val photos = media(ctx, false)
        val videos = media(ctx, true)
        return listOf(
            Count(Category.PHOTOS, photos.size, photos.sumOf { it.size }),
            Count(Category.VIDEOS, videos.size, videos.sumOf { it.size }),
            Count(Category.CONTACTS, contacts(ctx).size, 0),
            Count(Category.CALENDARS, events(ctx).size, 0),
        )
    }

    /** One run to `peer`; `progress(done, total)` as items arrive. Returns the report it sent. */
    suspend fun send(
        ctx: Context, node: FerryNode, peer: String, picked: Set<Category>, peerPlatform: String,
        progress: (Int, Int) -> Unit,
    ): FfiEvent.MigrateReport {
        val tmp = File(ctx.cacheDir, "migrate").apply { deleteRecursively(); mkdirs() }
        val moved = mutableMapOf<String, Pair<ULong, ULong>>()
        val failed = mutableListOf<String>()
        fun tally(cat: String, n: Int, bytes: ULong) {
            val (c, b) = moved[cat] ?: (0uL to 0uL)
            moved[cat] = (c + n.toULong()) to (b + bytes)
        }
        val media = buildList {
            if (Category.PHOTOS in picked) media(ctx, false).forEach { add("photos" to it) }
            if (Category.VIDEOS in picked) media(ctx, true).forEach { add("videos" to it) }
        }
        val ids = media.map { (cat, m) -> "$cat-${m.id}" }
        val pending = node.migratePending(peer, ids).toSet()
        val todo = media.filter { (cat, m) -> "$cat-${m.id}" in pending }
        val total = todo.size + (if (Category.CONTACTS in picked) 1 else 0) + (if (Category.CALENDARS in picked) 1 else 0)
        var done = 0
        progress(done, total)
        var finished = true
        try {
            for (chunk in todo.chunked(CHUNK)) {
                val items = chunk.mapNotNull { (cat, m) ->
                    val uri = ContentUris.withAppendedId(
                        if (cat == "videos") MediaStore.Video.Media.EXTERNAL_CONTENT_URI else MediaStore.Images.Media.EXTERNAL_CONTENT_URI, m.id,
                    )
                    val f = File(tmp, "${m.id}-${m.name.replace('/', '_')}")
                    runCatching {
                        ctx.contentResolver.openInputStream(uri)!!.use { i -> f.outputStream().use { i.copyTo(it) } }
                        f.setLastModified(m.takenMs)
                        FfiMigrateItem("$cat-${m.id}", cat, f.path, m.name)
                    }.onFailure { failed += m.name }.getOrNull()
                }
                val r = node.sendMigrate(peer, items)
                for (i in items) if (i.id in r.arrived) tally(i.category, 1, File(i.path).length().toULong())
                failed += r.failed
                items.forEach { File(it.path).delete() }
                done += chunk.size
                progress(done, total)
            }
            if (Category.CONTACTS in picked) {
                val cs = contacts(ctx)
                val f = File(tmp, "contacts.vcf").apply { writeText(migrateWriteVcards(cs)) }
                val r = node.sendMigrate(peer, listOf(FfiMigrateItem("contacts-${cs.hashCode()}", "contacts", f.path, "contacts.vcf")))
                if (r.failed.isEmpty()) tally("contacts", cs.size, f.length().toULong()) else failed += r.failed
                progress(++done, total)
            }
            if (Category.CALENDARS in picked) {
                val es = events(ctx)
                val f = File(tmp, "calendars.ics").apply { writeText(migrateWriteIcs(es)) }
                val r = node.sendMigrate(peer, listOf(FfiMigrateItem("calendars-${es.hashCode()}", "calendars", f.path, "calendars.ics")))
                if (r.failed.isEmpty()) tally("calendars", es.size, f.length().toULong()) else failed += r.failed
                progress(++done, total)
            }
        } catch (e: Exception) {
            Log.w(TAG, "new-phone run stopped: $e")
            finished = false
        } finally {
            tmp.deleteRecursively()
        }
        val skipped = buildList {
            if (failed.isNotEmpty()) add(FfiMigrateSkipped("Items that couldn't be read or placed", failed.size.toULong(), failed.take(3).joinToString(), ""))
            addAll(migrateStandardSkips("android", peerPlatform))
        }
        val report = FfiEvent.MigrateReport(moved.map { (k, v) -> FfiMigrateMoved(k, v.first, v.second) }, skipped, finished)
        runCatching { node.sendEvent(peer, report) }
        return report
    }

    // ---- new phone ----

    /** Imports what arrives from the old phone. */
    class Importer(private val ctx: Context, private val fromName: String) : FfiMigrateImporter {
        override fun importFile(path: String, category: String, modifiedMs: Long): Boolean = runCatching {
            val f = File(path)
            when (category) {
                "photos", "videos" -> media(f, category == "videos", modifiedMs)
                "contacts" -> contacts(f.readText())
                "calendars" -> calendar(f.readText())
                else -> return true // files stay where Ferry put them (Downloads)
            }
            f.delete()
            true
        }.onFailure { Log.w(TAG, "import $category: $it") }.getOrDefault(false)

        private fun media(f: File, video: Boolean, takenMs: Long) {
            val collection = if (video) MediaStore.Video.Media.EXTERNAL_CONTENT_URI else MediaStore.Images.Media.EXTERNAL_CONTENT_URI
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, f.name)
                put(MediaStore.MediaColumns.DATE_TAKEN, takenMs)
                put(MediaStore.MediaColumns.DATE_MODIFIED, takenMs / 1000)
                if (Build.VERSION.SDK_INT >= 29) {
                    put(MediaStore.MediaColumns.RELATIVE_PATH, (if (video) Environment.DIRECTORY_MOVIES else Environment.DIRECTORY_PICTURES) + "/From $fromName")
                    put(MediaStore.MediaColumns.IS_PENDING, 1)
                }
            }
            val uri: Uri = ctx.contentResolver.insert(collection, values) ?: error("MediaStore refused ${f.name}")
            ctx.contentResolver.openOutputStream(uri)!!.use { out -> f.inputStream().use { it.copyTo(out) } }
            if (Build.VERSION.SDK_INT >= 29) {
                ctx.contentResolver.update(uri, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
            }
        }

        private fun contacts(text: String) {
            for (c in migrateReadVcards(text)) {
                val ops = arrayListOf(
                    ContentProviderOperation.newInsert(ContactsContract.RawContacts.CONTENT_URI)
                        .withValue(ContactsContract.RawContacts.ACCOUNT_TYPE, null)
                        .withValue(ContactsContract.RawContacts.ACCOUNT_NAME, null).build(),
                )
                fun data(mime: String, vararg kv: Pair<String, Any?>) {
                    ops += ContentProviderOperation.newInsert(ContactsContract.Data.CONTENT_URI)
                        .withValueBackReference(ContactsContract.Data.RAW_CONTACT_ID, 0)
                        .withValue(ContactsContract.Data.MIMETYPE, mime)
                        .apply { kv.forEach { (k, v) -> withValue(k, v) } }.build()
                }
                data(
                    ContactsContract.CommonDataKinds.StructuredName.CONTENT_ITEM_TYPE,
                    ContactsContract.CommonDataKinds.StructuredName.GIVEN_NAME to c.given,
                    ContactsContract.CommonDataKinds.StructuredName.FAMILY_NAME to c.family,
                    ContactsContract.CommonDataKinds.StructuredName.DISPLAY_NAME to c.full,
                )
                for (p in c.phones) data(
                    ContactsContract.CommonDataKinds.Phone.CONTENT_ITEM_TYPE,
                    ContactsContract.CommonDataKinds.Phone.NUMBER to p.value,
                    ContactsContract.CommonDataKinds.Phone.TYPE to when (p.label) {
                        "mobile" -> ContactsContract.CommonDataKinds.Phone.TYPE_MOBILE
                        "home" -> ContactsContract.CommonDataKinds.Phone.TYPE_HOME
                        "work" -> ContactsContract.CommonDataKinds.Phone.TYPE_WORK
                        else -> ContactsContract.CommonDataKinds.Phone.TYPE_OTHER
                    },
                )
                for (e in c.emails) data(
                    ContactsContract.CommonDataKinds.Email.CONTENT_ITEM_TYPE,
                    ContactsContract.CommonDataKinds.Email.ADDRESS to e.value,
                    ContactsContract.CommonDataKinds.Email.TYPE to when (e.label) {
                        "home" -> ContactsContract.CommonDataKinds.Email.TYPE_HOME
                        "work" -> ContactsContract.CommonDataKinds.Email.TYPE_WORK
                        else -> ContactsContract.CommonDataKinds.Email.TYPE_OTHER
                    },
                )
                if (c.org.isNotEmpty()) data(ContactsContract.CommonDataKinds.Organization.CONTENT_ITEM_TYPE, ContactsContract.CommonDataKinds.Organization.COMPANY to c.org)
                if (c.note.isNotEmpty()) data(ContactsContract.CommonDataKinds.Note.CONTENT_ITEM_TYPE, ContactsContract.CommonDataKinds.Note.NOTE to c.note)
                if (c.birthday.isNotEmpty()) data(
                    ContactsContract.CommonDataKinds.Event.CONTENT_ITEM_TYPE,
                    ContactsContract.CommonDataKinds.Event.START_DATE to c.birthday,
                    ContactsContract.CommonDataKinds.Event.TYPE to ContactsContract.CommonDataKinds.Event.TYPE_BIRTHDAY,
                )
                ctx.contentResolver.applyBatch(ContactsContract.AUTHORITY, ops)
            }
        }

        /** A local calendar named for the old phone; its events go in there. */
        private fun localCalendar(): Long {
            val name = "From $fromName"
            val asAdapter = CalendarContract.Calendars.CONTENT_URI.buildUpon()
                .appendQueryParameter(CalendarContract.CALLER_IS_SYNCADAPTER, "true")
                .appendQueryParameter(CalendarContract.Calendars.ACCOUNT_NAME, "Ferry")
                .appendQueryParameter(CalendarContract.Calendars.ACCOUNT_TYPE, CalendarContract.ACCOUNT_TYPE_LOCAL).build()
            ctx.contentResolver.query(
                CalendarContract.Calendars.CONTENT_URI, arrayOf(CalendarContract.Calendars._ID),
                "${CalendarContract.Calendars.CALENDAR_DISPLAY_NAME} = ?", arrayOf(name), null,
            )?.use { if (it.moveToFirst()) return it.getLong(0) }
            val v = ContentValues().apply {
                put(CalendarContract.Calendars.ACCOUNT_NAME, "Ferry")
                put(CalendarContract.Calendars.ACCOUNT_TYPE, CalendarContract.ACCOUNT_TYPE_LOCAL)
                put(CalendarContract.Calendars.NAME, name)
                put(CalendarContract.Calendars.CALENDAR_DISPLAY_NAME, name)
                put(CalendarContract.Calendars.CALENDAR_ACCESS_LEVEL, CalendarContract.Calendars.CAL_ACCESS_OWNER)
                put(CalendarContract.Calendars.OWNER_ACCOUNT, "Ferry")
                put(CalendarContract.Calendars.VISIBLE, 1)
                put(CalendarContract.Calendars.SYNC_EVENTS, 1)
            }
            return ContentUris.parseId(ctx.contentResolver.insert(asAdapter, v)!!)
        }

        private fun calendar(text: String) {
            val cal = localCalendar()
            for (e in migrateReadIcs(text)) {
                val v = ContentValues().apply {
                    put(CalendarContract.Events.CALENDAR_ID, cal)
                    put(CalendarContract.Events.TITLE, e.title)
                    put(CalendarContract.Events.DTSTART, e.startMs)
                    put(CalendarContract.Events.ALL_DAY, if (e.allDay) 1 else 0)
                    put(CalendarContract.Events.EVENT_TIMEZONE, if (e.allDay) "UTC" else TimeZone.getDefault().id)
                    put(CalendarContract.Events.EVENT_LOCATION, e.location)
                    put(CalendarContract.Events.DESCRIPTION, e.notes)
                    if (e.repeat.isNotEmpty()) {
                        put(CalendarContract.Events.RRULE, "FREQ=${e.repeat}")
                        put(CalendarContract.Events.DURATION, "PT${(e.endMs - e.startMs) / 1000}S")
                    } else {
                        put(CalendarContract.Events.DTEND, e.endMs)
                    }
                }
                ctx.contentResolver.insert(CalendarContract.Events.CONTENT_URI, v)
            }
        }
    }
}
