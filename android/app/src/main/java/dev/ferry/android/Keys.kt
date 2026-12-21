package dev.ferry.android

import android.content.Context
import android.content.pm.PackageManager
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import android.util.Log
import dev.ferry.core.FerryException
import dev.ferry.core.FfiKeyStore
import java.io.File
import java.io.FileOutputStream
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Seals small secrets for one entry [name] (bound in, so sealed bytes can't be moved to another entry). */
interface Sealer {
    fun seal(name: String, plain: ByteArray): ByteArray
    fun open(name: String, sealed: ByteArray): ByteArray
}

/**
 * The core's key store on Android (S3, T20): each entry is `<dir>/<name>.sealed`, holding the key
 * sealed by [sealer] (Android Keystore in the app), written atomically. No key bytes are ever in a
 * file in the clear. [dir] should be in `noBackupFilesDir`: the Keystore key never leaves the
 * phone, so a backup restored elsewhere couldn't be opened anyway. Pure Kotlin, tested on the JVM.
 */
class SealedKeyStore(private val dir: File, private val sealer: Sealer) : FfiKeyStore {
    override fun get(name: String): ByteArray? {
        val f = file(name)
        if (!f.exists()) return null
        return try {
            sealer.open(name, f.readBytes())
        } catch (e: Exception) {
            // Never treated as missing: a new device key would lose every pairing.
            throw FerryException.Failed("can't unseal $name: ${e.message ?: e}")
        }
    }

    override fun put(name: String, value: ByteArray) {
        val f = file(name)
        dir.mkdirs()
        val tmp = File(dir, "$name.tmp")
        try {
            FileOutputStream(tmp).use {
                it.write(sealer.seal(name, value))
                it.fd.sync()
            }
        } catch (e: Exception) {
            tmp.delete()
            throw FerryException.Failed("can't save $name: ${e.message ?: e}")
        }
        if (!tmp.renameTo(f)) throw FerryException.Failed("can't save $name")
    }

    override fun delete(name: String) {
        val f = file(name)
        if (f.exists() && !f.delete()) throw FerryException.Failed("can't delete $name")
    }

    private fun file(name: String): File {
        if (!NAME.matches(name)) throw FerryException.Failed("bad key name")
        return File(dir, "$name.sealed")
    }

    private companion object {
        val NAME = Regex("[a-z0-9][a-z0-9.]{0,95}")
    }
}

/**
 * AES-256-GCM with a key that lives in Android Keystore (StrongBox when the phone has one) and
 * can't be exported. Layout: version (1) + IV (12) + ciphertext and tag; the entry name is the AAD.
 */
class KeystoreSealer(private val ctx: Context) : Sealer {
    private val key: SecretKey by lazy { loadOrCreate() }

    override fun seal(name: String, plain: ByteArray): ByteArray {
        val c = Cipher.getInstance(AES_GCM)
        c.init(Cipher.ENCRYPT_MODE, key) // the Keystore picks a random IV
        c.updateAAD(name.toByteArray())
        val iv = c.iv
        check(iv.size == IV_LEN) { "unexpected IV length" }
        return byteArrayOf(VERSION) + iv + c.doFinal(plain)
    }

    override fun open(name: String, sealed: ByteArray): ByteArray {
        require(sealed.size > 1 + IV_LEN && sealed[0] == VERSION) { "unknown format" }
        val c = Cipher.getInstance(AES_GCM)
        c.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, sealed, 1, IV_LEN))
        c.updateAAD(name.toByteArray())
        return c.doFinal(sealed, 1 + IV_LEN, sealed.size - 1 - IV_LEN)
    }

    private fun loadOrCreate(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (ks.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val strongBox = ctx.packageManager.hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)
        fun make(strong: Boolean): SecretKey {
            val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setIsStrongBoxBacked(strong)
                .build()
            return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE).run {
                init(spec)
                generateKey()
            }
        }
        return if (strongBox) {
            try {
                make(true)
            } catch (e: StrongBoxUnavailableException) {
                Log.w(TAG, "StrongBox unavailable, using the TEE", e)
                make(false)
            }
        } else {
            make(false)
        }
    }

    private companion object {
        const val ANDROID_KEYSTORE = "AndroidKeyStore"
        const val ALIAS = "ferry-keys"
        const val AES_GCM = "AES/GCM/NoPadding"
        const val IV_LEN = 12
        const val VERSION: Byte = 1
    }
}

object Keys {
    /** The app's key store; the core moves the old 0600 key files into it on first start. */
    fun store(ctx: Context): FfiKeyStore = SealedKeyStore(File(ctx.noBackupFilesDir, "ferry-keys"), KeystoreSealer(ctx))
}
