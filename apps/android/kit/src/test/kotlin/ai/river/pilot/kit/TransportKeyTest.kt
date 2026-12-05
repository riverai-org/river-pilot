package ai.river.pilot.kit

import java.io.File
import java.nio.file.Files
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** AES-GCM with a key in memory: what the app's Keystore wrap does, for tests. */
class SoftwareSecretWrap : SecretWrap {
    var key: SecretKey? = newKey()
    var destroyed = 0

    override fun seal(plain: ByteArray, aad: ByteArray): SecretWrap.Sealed {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key ?: newKey().also { key = it })
        cipher.updateAAD(aad)
        return SecretWrap.Sealed(cipher.iv, cipher.doFinal(plain))
    }

    override fun open(sealed: SecretWrap.Sealed, aad: ByteArray): ByteArray {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(
            Cipher.DECRYPT_MODE,
            checkNotNull(key) { "the key is gone" },
            GCMParameterSpec(128, sealed.nonce),
        )
        cipher.updateAAD(aad)
        return cipher.doFinal(sealed.box)
    }

    override fun destroy() {
        destroyed += 1
        key = null
    }

    companion object {
        fun newKey(): SecretKey = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()
    }
}

class TransportKeyTest {
    private val directory = Files.createTempDirectory("river-pilot transport-").toFile()
    private val wrap = SoftwareSecretWrap()
    private var made = 0
    private val store =
        TransportKeyFile(File(directory, "river-pilot-transport"), wrap) {
            made += 1
            ByteArray(32).also { SecureRandom().nextBytes(it) }
        }
    private val device = SoftwareDeviceKey().publicKey
    private val file = File(directory, "river-pilot-transport/${TransportKeyFile.NAME}")

    @AfterTest
    fun clean() {
        directory.deleteRecursively()
    }

    @Test
    fun theKeyIsMadeOnceAndKeptSealed() {
        val first = store.load(device)
        assertEquals(32, first.size)
        assertContentEquals(first, store.load(device))
        assertEquals(1, made)
        val saved = file.readBytes()
        assertFalse(
            saved.toList().windowed(32).any { it == first.toList() },
            "the file never holds the key in the clear",
        )
        assertFalse(
            File(file.parentFile, "${TransportKeyFile.NAME}.partial").exists(),
            "the write left nothing behind",
        )
    }

    @Test
    fun aKeySealedForAnotherDeviceKeyGivesWayToANewOne() {
        val first = store.load(device)
        val second = store.load(SoftwareDeviceKey().publicKey)
        assertFalse(first.contentEquals(second), "bound to the device key it serves")
        assertEquals(2, made)
    }

    @Test
    fun anUnreadableFileOrALostWrapKeyGivesWayToANewOne() {
        val first = store.load(device)
        for (damage in
            listOf(
                byteArrayOf(),
                byteArrayOf(2, 12),
                file.readBytes().copyOf(10),
                file.readBytes().also { it[it.size - 1] = (it[it.size - 1] + 1).toByte() },
            )) {
            val before = store.load(device)
            file.writeBytes(damage)
            val after = store.load(device)
            assertFalse(before.contentEquals(after))
            assertContentEquals(after, store.load(device), "and the new one is kept")
        }
        // The Keystore lost its key (a wipe): the file no longer opens.
        val kept = store.load(device)
        wrap.key = SoftwareSecretWrap.newKey()
        assertFalse(kept.contentEquals(store.load(device)))
        assertFalse(first.contentEquals(store.load(device)))
    }

    @Test
    fun forgettingDeletesTheKeyAndTheKeyThatSealedIt() {
        val first = store.load(device)
        store.forget()
        assertFalse(file.exists())
        assertEquals(1, wrap.destroyed)
        assertFalse(first.contentEquals(store.load(device)))
        store.forget()
        store.forget()
        assertTrue(wrap.destroyed >= 3, "forgetting again is harmless")
    }

    @Test
    fun aSecretOfAnotherLengthIsNeverSaved() {
        val short = TransportKeyFile(File(directory, "short"), wrap) { ByteArray(16) }
        assertFailsWith<IllegalStateException> { short.load(device) }
        assertFalse(File(directory, "short/${TransportKeyFile.NAME}").exists())
    }
}
