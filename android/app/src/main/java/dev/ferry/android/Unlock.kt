package dev.ferry.android

import android.app.Activity
import android.app.KeyguardManager
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.Bundle
import android.os.CancellationSignal
import android.os.SystemClock
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import androidx.core.content.edit
import dev.ferry.core.FfiEvent
import dev.ferry.core.unlockCode
import dev.ferry.core.unlockMessage
import kotlinx.coroutines.flow.MutableStateFlow
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.spec.ECGenParameterSpec

/**
 * Unlocking a computer's lock screen with this phone (spec 12). For each computer switched on
 * here, the phone makes a P-256 key in the Android Keystore that signs only right after this
 * phone's own fingerprint, face or screen-lock check (every time). It asks Android to stop the key
 * when a fingerprint or face is added; Android may keep it, as the screen lock can confirm too (and
 * adding one needs the screen lock). The computer keeps the public key after the person checks
 * the same code on both screens. Each unlock is a fresh challenge the person confirms here.
 * Linux lock screens for now; everything starts off.
 */
object Unlock {
    private const val PEERS = "unlock_peers"
    private var prefs: SharedPreferences? = null
    val allowed = MutableStateFlow<Set<String>>(emptySet())

    /** How long a request can be answered after it arrives (the computer waits 24 s). */
    const val ANSWER_MS = 22_000L
    const val NOT_ON = "Unlock isn't on for this computer in Ferry on the phone"

    fun init(ctx: Context) {
        val p = ctx.getSharedPreferences("grants", Context.MODE_PRIVATE)
        prefs = p
        allowed.value = p.getStringSet(PEERS, emptySet()).orEmpty().toSet()
    }

    fun alias(peerId: String) = "ferry-unlock-$peerId"

    /** Why the phone can't unlock computers, or null. */
    fun unavailable(ctx: Context): String? = when {
        Build.VERSION.SDK_INT < 30 -> "Needs Android 11 or newer"
        !ctx.getSystemService(KeyguardManager::class.java).isDeviceSecure -> "Set a screen lock on this phone first"
        else -> null
    }

    /** Turns unlocking [peerId] on (makes its key and offers it) or off (deletes it, withdraws it). */
    fun set(ctx: Context, peerId: String, on: Boolean): String? {
        if (on) {
            unavailable(ctx)?.let { return it }
            val key = try {
                makeKey(peerId)
            } catch (e: Exception) {
                Log.w(FILES_TAG, "unlock key: ${e.text()}")
                return "The phone couldn't make an unlock key"
            }
            save(allowed.value + peerId)
            Outbox.send(peerId, FfiEvent.UnlockEnroll(key))
        } else {
            save(allowed.value - peerId)
            deleteKey(peerId)
            Outbox.send(peerId, FfiEvent.UnlockEnroll(ByteArray(0)))
        }
        return null
    }

    /** A computer was forgotten: its key goes too. */
    fun forget(peerId: String) {
        save(allowed.value - peerId)
        deleteKey(peerId)
    }

    private fun save(s: Set<String>) {
        prefs?.edit { putStringSet(PEERS, s) }
        allowed.value = s
    }

    /** The six digits the computer shows too, or null without a key. */
    fun code(peerId: String): String? = runCatching {
        keyStore().getCertificate(alias(peerId))?.publicKey?.encoded?.let { unlockCode(it) }
    }.getOrNull()

    private fun keyStore() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun deleteKey(peerId: String) = runCatching { keyStore().deleteEntry(alias(peerId)) }

    @RequiresApi(30)
    private fun spec(peerId: String, strongBox: Boolean) =
        KeyGenParameterSpec.Builder(alias(peerId), KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .setUserAuthenticationRequired(true)
            // every signature needs a fresh check: 0 = no time window
            .setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL)
            .setInvalidatedByBiometricEnrollment(true)
            .setIsStrongBoxBacked(strongBox)
            .build()

    /** A new key pair for [peerId]; returns the public key (SPKI DER). */
    private fun makeKey(peerId: String): ByteArray {
        check(Build.VERSION.SDK_INT >= 30)
        deleteKey(peerId)
        val gen = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore")
        val pair = try {
            gen.initialize(spec(peerId, true))
            gen.generateKeyPair()
        } catch (e: StrongBoxUnavailableException) {
            gen.initialize(spec(peerId, false))
            gen.generateKeyPair()
        }
        return pair.public.encoded
    }

    fun privateKey(peerId: String): PrivateKey? = runCatching { keyStore().getKey(alias(peerId), null) as? PrivateKey }.getOrNull()

    /** True when [peerId] may ask: switched on here with a key. */
    fun mayAsk(peerId: String, allowed: Set<String>, hasKey: Boolean) = peerId in allowed && hasKey

    /** A computer's lock screen asks. Answered with a no at once when this computer isn't on. */
    fun fromComputer(ctx: Context, peerId: String, from: String, challenge: ByteArray, account: String, timeMs: Long) {
        if (!mayAsk(peerId, allowed.value, privateKey(peerId) != null) || challenge.size != 32) {
            return Outbox.send(peerId, FfiEvent.UnlockAnswer(challenge, false, ByteArray(0), NOT_ON))
        }
        val open = Intent(ctx, UnlockActivity::class.java)
            .putExtra(UnlockActivity.PEER, peerId).putExtra(UnlockActivity.FROM, from)
            .putExtra(UnlockActivity.CHALLENGE, challenge).putExtra(UnlockActivity.ACCOUNT, account)
            .putExtra(UnlockActivity.TIME, timeMs).putExtra(UnlockActivity.AT, SystemClock.elapsedRealtime())
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Ferry.uiVisible > 0) return ctx.startActivity(open)
        Notifs.post(
            ctx,
            Notifs.ID_UNLOCK,
            Notifs.builder(ctx, Notifs.CH_ASK, "Unlock $from?")
                .setContentText("Tap to confirm with your fingerprint, face or screen lock.")
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setCategory(NotificationCompat.CATEGORY_STATUS)
                .setContentIntent(Notifs.activity(ctx, Notifs.ID_UNLOCK, open))
                .setTimeoutAfter(ANSWER_MS)
                .setAutoCancel(true)
                .build(),
        )
    }
}

/** Asks for the phone's own check, then signs the computer's challenge and closes. */
class UnlockActivity : Activity() {
    companion object {
        const val PEER = "dev.ferry.android.unlock.PEER"
        const val FROM = "dev.ferry.android.unlock.FROM"
        const val CHALLENGE = "dev.ferry.android.unlock.CHALLENGE"
        const val ACCOUNT = "dev.ferry.android.unlock.ACCOUNT"
        const val TIME = "dev.ferry.android.unlock.TIME"
        const val AT = "dev.ferry.android.unlock.AT"
    }

    private lateinit var peerId: String
    private var challenge = ByteArray(0)
    private var answered = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        Notifs.cancel(this, Notifs.ID_UNLOCK)
        peerId = intent.getStringExtra(PEER).orEmpty()
        challenge = intent.getByteArrayExtra(CHALLENGE) ?: ByteArray(0)
        val from = intent.getStringExtra(FROM) ?: "your computer"
        val account = intent.getStringExtra(ACCOUNT).orEmpty()
        val timeMs = intent.getLongExtra(TIME, 0)
        val at = intent.getLongExtra(AT, 0)
        if (savedInstanceState != null) return finish()
        if (SystemClock.elapsedRealtime() - at > Unlock.ANSWER_MS) {
            Ferry.toast(this, "That unlock request from $from expired. Try again on the computer.")
            return finish()
        }
        if (Build.VERSION.SDK_INT < 30) return answer(false, ByteArray(0), "Needs Android 11 or newer")
        val node = Ferry.node.value ?: return answer(false, ByteArray(0), "Ferry isn't running on the phone")
        val key = Unlock.privateKey(peerId) ?: return answer(false, ByteArray(0), Unlock.NOT_ON)
        val message = unlockMessage(peerId, node.deviceId(), account, challenge, timeMs)
        val sig = Signature.getInstance("SHA256withECDSA")
        try {
            sig.initSign(key)
        } catch (e: KeyPermanentlyInvalidatedException) {
            Unlock.forget(peerId)
            Outbox.send(peerId, FfiEvent.UnlockEnroll(ByteArray(0)))
            return answer(false, ByteArray(0), "The phone's fingerprints or face changed. Turn Unlock on again on the phone.")
        } catch (e: Exception) {
            return answer(false, ByteArray(0), "The phone couldn't use its unlock key")
        }
        prompt(from, account, sig, message)
    }

    @RequiresApi(30)
    private fun prompt(from: String, account: String, sig: Signature, message: ByteArray) {
        val prompt = BiometricPrompt.Builder(this)
            .setTitle("Unlock $from?")
            .setSubtitle(if (account.isEmpty()) "Its lock screen asked" else "Account $account")
            .setAllowedAuthenticators(Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL)
            .build()
        prompt.authenticate(
            BiometricPrompt.CryptoObject(sig),
            CancellationSignal(),
            mainExecutor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    val signed = try {
                        val s = result.cryptoObject?.signature ?: error("no signature from the prompt")
                        s.update(message)
                        s.sign()
                    } catch (e: Exception) {
                        Log.w(FILES_TAG, "unlock sign failed: ${e.text()}")
                        return answer(false, ByteArray(0), "The phone couldn't sign")
                    }
                    Ferry.toast(this@UnlockActivity, "Sent to $from")
                    answer(true, signed, "")
                }

                override fun onAuthenticationError(code: Int, text: CharSequence) = answer(false, ByteArray(0), "Declined on the phone")
            },
        )
    }

    private fun answer(ok: Boolean, signature: ByteArray, detail: String) {
        if (!answered && peerId.isNotEmpty()) {
            answered = true
            Outbox.send(peerId, FfiEvent.UnlockAnswer(challenge, ok, signature, detail))
        }
        finish()
    }
}
