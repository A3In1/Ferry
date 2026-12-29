package dev.ferry.android

import java.net.Inet6Address
import java.net.InetAddress
import kotlin.coroutines.cancellation.CancellationException

/** Pure helpers (unit-tested on the JVM). */
object Tickets {
    private const val PREFIX = "ferry://pair?"

    /** The pairing ticket in a deep link, scanned QR text or pasted text; null if it isn't one. */
    fun extract(text: String?): String? = text?.trim()?.takeIf { it.startsWith(PREFIX) && it.length > PREFIX.length }

    /**
     * The device name a ticket names (`n=`, percent-decoded), to show before pairing from a link
     * (S5). Only for display: the core checks the ticket itself. Null if it has none or is malformed.
     */
    fun target(ticket: String): String? {
        val q = ticket.removePrefix(PREFIX)
        val raw = q.split('&').firstOrNull { it.startsWith("n=") }?.removePrefix("n=") ?: return null
        val out = java.io.ByteArrayOutputStream()
        var i = 0
        while (i < raw.length) {
            val c = raw[i]
            if (c == '%') {
                val b = raw.substring(i + 1, minOf(i + 3, raw.length)).toIntOrNull(16) ?: return null
                if (i + 3 > raw.length) return null
                out.write(b)
                i += 3
            } else {
                out.write(c.code)
                i++
            }
        }
        val name = out.toString(Charsets.UTF_8.name()).filter { !it.isISOControl() }.trim().take(64)
        return name.ifEmpty { null }
    }

    /** The ticket's `id=` (the showing device's id), for matching a device the picker found. */
    fun id(ticket: String): String? =
        ticket.removePrefix(PREFIX).split('&').firstOrNull { it.startsWith("id=") }?.removePrefix("id=")?.ifEmpty { null }

    /**
     * The same ticket with its addresses (`a=`) replaced: for addresses the system picker gave
     * (Android 17 without local network access only lets us dial those).
     */
    fun withAddrs(ticket: String, addrs: List<String>): String {
        val parts = ticket.removePrefix(PREFIX).split('&').filterNot { it.startsWith("a=") }
        return PREFIX + (parts + ("a=" + addrs.take(16).joinToString(","))).joinToString("&")
    }

    /**
     * A pairing link from outside the app with only the addresses on this phone's own network:
     * private IPv4, IPv6 link-local and unique-local, or an IPv6 address in one of the phone's own
     * /64s. Null when it names only other addresses (a web page could point at a computer
     * anywhere on the internet). A ticket without addresses is found nearby by its id, so it stays.
     */
    fun localOnly(ticket: String, own: Collection<InetAddress>): String? {
        val addrs = ticket.removePrefix(PREFIX).split('&').firstOrNull { it.startsWith("a=") }
            ?.removePrefix("a=").orEmpty().split(',').filter { it.isNotEmpty() }
        if (addrs.isEmpty()) return ticket
        val keep = addrs.filter { isLocal(it, own) }
        return if (keep.isEmpty()) null else withAddrs(ticket, keep)
    }

    /** "ip:port" or "[ip%scope]:port" on this phone's own network. Numeric addresses only. */
    fun isLocal(hostPort: String, own: Collection<InetAddress>): Boolean {
        val host = if (hostPort.startsWith('[')) hostPort.substringAfter('[').substringBefore(']') else hostPort.substringBeforeLast(':')
        val literal = host.substringBefore('%')
        // numeric only, so this never looks a name up
        val numeric = if (':' in literal) literal.all { it.isDigit() || it in "abcdefABCDEF.:" } else Regex("\\d{1,3}(\\.\\d{1,3}){3}").matches(literal)
        if (!numeric) return false
        val ip = runCatching { InetAddress.getByName(literal) }.getOrNull() ?: return false
        if (ip.isLoopbackAddress || ip.isLinkLocalAddress || ip.isSiteLocalAddress) return true
        if (ip !is Inet6Address) return false
        val b = ip.address
        if (b[0].toInt() and 0xFE == 0xFC) return true // unique-local fc00::/7
        return own.any { it is Inet6Address && !it.isLinkLocalAddress && it.address.copyOfRange(0, 8).contentEquals(b.copyOfRange(0, 8)) }
    }

    /** What people type for an 8-digit pairing code: digits, ignoring spaces and dashes. Null if not 8 digits. */
    fun code(typed: String): String? = typed.filter { !it.isWhitespace() && it != '-' }.takeIf { it.length == 8 && it.all(Char::isDigit) }

    /**
     * "ip:port" as the core parses it (Rust `SocketAddr`): IPv6 in brackets, link-local
     * scope as the numeric interface index (`InetAddress` prints the interface name).
     */
    fun hostPort(host: String, scopeId: Int, port: Int): String {
        val h = host.substringBefore('%')
        if (':' !in h) return "$h:$port"
        return if (scopeId != 0) "[$h%$scopeId]:$port" else "[$h]:$port"
    }
}

fun Throwable.text(): String = message ?: toString()

/** For people, not logs: see [Errors.friendly]. */
fun Throwable.friendly(): String = Errors.friendly(text())

object Errors {
    private const val REACH = "Couldn't reach your computer. Check that Ferry is open on it and both are on the same Wi-Fi, or plug in the USB cable."

    /** (any of these, lowercase) → what to tell the user. First match wins. */
    private val known = listOf(
        listOf("invalid, expired or used ticket", "no ticket is shown", "rejected the ticket") to
            "That QR code has expired or was already used. Show a new one in Ferry on your computer.",
        listOf("not a ferry pairing ticket", "bad ticket", "ticket has no", "malformed ticket", "ticket name", "percent escape") to
            "That isn't a Ferry pairing code. Scan the QR code that Ferry shows on your computer.",
        listOf("isn't showing a pairing code") to "That device isn't showing a code any more. Show a new code on it and try again.",
        listOf("declined on the other device") to "Pairing was declined on the other device.",
        listOf("declined on this device") to "Pairing was cancelled on this phone.",
        listOf("not paired") to "Your computer doesn't recognise this phone any more. Forget it here, then pair again.",
        listOf("blake3 mismatch", "shorter than its resume", "shrank while sending", "ended after") to
            "The file changed or was damaged on the way. Try sending it again.",
        listOf("no space", "enospc", "disk full") to "There isn't enough free storage.",
        listOf("permission denied", "eacces") to "Ferry isn't allowed to read that file.",
        listOf("timed out", "went away", "connection lost", "connect to the other device", "not acknowledged", "connection refused",
            "unreachable", "no route", "closed") to REACH,
    )

    /** A core or Android error message → plain text for a toast or notification (the raw text goes to the log). */
    fun friendly(raw: String): String {
        val s = raw.removePrefix("reason=").trim()
        val low = s.lowercase()
        known.firstOrNull { (keys, _) -> keys.any { it in low } }?.let { return it.second }
        if (s.isEmpty()) return "Something went wrong. Try again."
        return s.replaceFirstChar { it.uppercase() }.take(200)
    }
}

/** "1 file", "3 files". */
fun count(n: Int, noun: String) = "$n $noun" + if (n == 1) "" else "s"

/** "A", "A and B", "A, B and C". */
fun joinAnd(items: List<String>) = if (items.size < 2) items.joinToString() else items.dropLast(1).joinToString() + " and " + items.last()

/** [runCatching] for suspend code: lets coroutine cancellation through instead of swallowing it. */
inline fun <T> catching(block: () -> T): Result<T> = try {
    Result.success(block())
} catch (e: CancellationException) {
    throw e
} catch (e: Exception) {
    Result.failure(e)
}
