package ai.river.pilot.kit

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.file.Files
import java.nio.file.StandardCopyOption

/**
 * Seals small secrets with a key the app never holds: on Android, a non-exportable AES-GCM key in
 * the Keystore.
 */
interface SecretWrap {
    /** `plain`, sealed under a fresh nonce, with `aad` bound to it. */
    fun seal(plain: ByteArray, aad: ByteArray): Sealed

    /**
     * What [seal] sealed with the same `aad`; throws when the tag does not verify or the key is
     * gone.
     */
    fun open(sealed: Sealed, aad: ByteArray): ByteArray

    /** Deletes the key: nothing sealed with it opens again. */
    fun destroy()

    class Sealed(val nonce: ByteArray, val box: ByteArray)
}

/**
 * This phone's Iroh transport key: 32 random bytes that river-pilot-mobile-ffi makes an Ed25519 key of.
 * It is only a transport key: it gets the phone a slot before the hello, and the hello's signature
 * by the device key still decides. It is kept sealed by [wrap], bound to the device key it serves
 * (`binding`), in one file in `directory` (the app's no-backup storage), and handed out only to
 * start an endpoint; the caller clears the bytes once it has.
 *
 * A file that is missing, unreadable, or sealed for another device key or by a key the wrap no
 * longer has gives way to a new transport key. The River Pilot then admits the phone by its device key as
 * a stranger, and the phone registers the new key on that connection.
 */
class TransportKeyFile(
    private val directory: File,
    private val wrap: SecretWrap,
    private val newSecret: () -> ByteArray,
) {
    private val file = File(directory, NAME)

    /** The transport key for the device key `binding`, made the first time. */
    @Synchronized
    fun load(binding: ByteArray): ByteArray {
        read(binding)?.let {
            return it
        }
        val secret = newSecret()
        check(secret.size == SECRET_BYTES) { "a transport key of ${secret.size} bytes" }
        write(wrap.seal(secret, aad(binding)))
        return secret
    }

    /** Forgets the transport key and the key that sealed it, as forgetting a pairing does. */
    @Synchronized
    fun forget() {
        if (file.exists() && !file.delete()) throw IOException("could not delete $file")
        wrap.destroy()
    }

    private fun read(binding: ByteArray): ByteArray? {
        val bytes =
            try {
                file.readBytes()
            } catch (missing: IOException) {
                return null
            }
        // The version, the nonce's length, the nonce, then the sealed key.
        if (bytes.size < 2 || bytes[0] != VERSION) return null
        val nonceLength = bytes[1].toInt() and 0xff
        if (nonceLength == 0 || bytes.size <= 2 + nonceLength) return null
        val sealed =
            SecretWrap.Sealed(
                bytes.copyOfRange(2, 2 + nonceLength),
                bytes.copyOfRange(2 + nonceLength, bytes.size),
            )
        val secret = runCatching { wrap.open(sealed, aad(binding)) }.getOrNull() ?: return null
        if (secret.size != SECRET_BYTES) {
            secret.fill(0)
            return null
        }
        return secret
    }

    /** Replaces the file whole: a crash leaves the old file or the new one, never part of one. */
    private fun write(sealed: SecretWrap.Sealed) {
        check(sealed.nonce.size in 1..255) { "a nonce of ${sealed.nonce.size} bytes" }
        if (!directory.isDirectory && !directory.mkdirs())
            throw IOException("could not create $directory")
        val partial = File(directory, "$NAME.partial")
        FileOutputStream(partial).use { out ->
            out.write(byteArrayOf(VERSION, sealed.nonce.size.toByte()))
            out.write(sealed.nonce)
            out.write(sealed.box)
            out.fd.sync()
        }
        Files.move(
            partial.toPath(),
            file.toPath(),
            StandardCopyOption.REPLACE_EXISTING,
            StandardCopyOption.ATOMIC_MOVE,
        )
    }

    private fun aad(binding: ByteArray): ByteArray = CONTEXT + byteArrayOf(0) + binding

    companion object {
        const val NAME = "transport-key"
        const val SECRET_BYTES = 32
        private const val VERSION: Byte = 1
        private val CONTEXT = "river-pilot-transport-key-v1".toByteArray()
    }
}
