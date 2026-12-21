package dev.ferry.android

import dev.ferry.core.FerryException
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.spec.GCMParameterSpec

/** The same sealing as [KeystoreSealer], with a JVM key (Android Keystore needs a device). */
private class JvmSealer : Sealer {
    private val key = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()

    override fun seal(name: String, plain: ByteArray): ByteArray {
        val iv = ByteArray(12).also { SecureRandom().nextBytes(it) }
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key, GCMParameterSpec(128, iv))
        c.updateAAD(name.toByteArray())
        return byteArrayOf(1) + iv + c.doFinal(plain)
    }

    override fun open(name: String, sealed: ByteArray): ByteArray {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, sealed, 1, 12))
        c.updateAAD(name.toByteArray())
        return c.doFinal(sealed, 13, sealed.size - 13)
    }
}

class KeysTest {
    private val dir: File = Files.createTempDirectory("keys").toFile()
    private val store = SealedKeyStore(dir, JvmSealer())
    private val key = ByteArray(32) { (it * 7 + 3).toByte() }

    @Test
    fun roundTripAndDelete() {
        assertNull(store.get("identity"))
        store.put("identity", key)
        assertArrayEquals(key, store.get("identity"))
        store.put("peer.abc.presence", key)
        store.delete("identity")
        store.delete("identity")
        assertNull(store.get("identity"))
        assertArrayEquals(key, store.get("peer.abc.presence"))
        assertEquals(listOf("peer.abc.presence.sealed"), dir.list()!!.sorted())
    }

    @Test
    fun noKeyBytesInFiles() {
        store.put("identity", key)
        val onDisk = File(dir, "identity.sealed").readBytes()
        val text = String(onDisk, Charsets.ISO_8859_1)
        assertFalse(text.contains(String(key, Charsets.ISO_8859_1)))
        assertFalse(String(onDisk).contains(key.joinToString("") { "%02x".format(it) }))
    }

    @Test
    fun sealedBytesAreBoundToTheirName() {
        store.put("identity", key)
        File(dir, "identity.sealed").copyTo(File(dir, "presence.sealed"))
        assertThrows(FerryException.Failed::class.java) { store.get("presence") }
    }

    @Test
    fun damageIsAnErrorNotAMissingKey() {
        store.put("identity", key)
        val f = File(dir, "identity.sealed")
        f.writeBytes(f.readBytes().also { it[it.size - 1] = (it[it.size - 1] + 1).toByte() })
        assertThrows(FerryException.Failed::class.java) { store.get("identity") }
    }

    @Test
    fun namesAreChecked() {
        for (bad in listOf("", "../x", "a/b", ".hidden", "Upper")) {
            assertThrows(FerryException.Failed::class.java) { store.put(bad, key) }
        }
        assertTrue(dir.list()!!.isEmpty())
    }
}
