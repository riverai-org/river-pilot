package ai.river.pilot

import ai.river.pilot.kit.SecretWrap
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import java.security.ProviderException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Seals with an AES-256-GCM key in the Android Keystore, which the app cannot read or export: in
 * StrongBox where the phone has it, else wherever the phone's Keystore keeps keys. It asks for no
 * user authentication, so a reconnect works while the phone is locked after its first unlock, as
 * the device key's signature does.
 */
class KeystoreSecretWrap(private val context: Context, private val alias: String = ALIAS) :
    SecretWrap {
    override fun seal(plain: ByteArray, aad: ByteArray): SecretWrap.Sealed {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key() ?: generate())
        cipher.updateAAD(aad)
        val box = cipher.doFinal(plain)
        return SecretWrap.Sealed(cipher.iv, box)
    }

    override fun open(sealed: SecretWrap.Sealed, aad: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(
            Cipher.DECRYPT_MODE,
            checkNotNull(key()) { "the transport key's wrapping key is gone" },
            GCMParameterSpec(TAG_BITS, sealed.nonce),
        )
        cipher.updateAAD(aad)
        return cipher.doFinal(sealed.box)
    }

    override fun destroy() {
        store().deleteEntry(alias)
    }

    private fun store() = KeyStore.getInstance(KEYSTORE).apply { load(null) }

    private fun key(): SecretKey? =
        (store().getEntry(alias, null) as? KeyStore.SecretKeyEntry)?.secretKey

    private fun generate(): SecretKey {
        val strongBox =
            Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
                context.packageManager.hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)
        return try {
            generate(strongBox)
        } catch (unavailable: ProviderException) {
            // StrongBoxUnavailableException, from API 28: the phone said it had StrongBox and has
            // none free.
            if (!strongBox) throw unavailable
            generate(strongBox = false)
        }
    }

    private fun generate(strongBox: Boolean): SecretKey {
        val spec =
            KeyGenParameterSpec.Builder(
                    alias,
                    KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
                )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .apply {
                    if (strongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P)
                        setIsStrongBoxBacked(true)
                }
                .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE).run {
            init(spec)
            generateKey()
        }
    }

    private companion object {
        const val ALIAS = "river-pilot-transport-wrap"
        const val KEYSTORE = "AndroidKeyStore"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val TAG_BITS = 128
    }
}
