package ai.river.pilot

import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.DeviceKey
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.RemovalMarks
import ai.river.pilot.kit.signDer
import ai.river.pilot.kit.x963
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import androidx.core.content.edit
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.ProviderException
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec

/**
 * This phone's device key, in the Android Keystore: its private half cannot
 * be exported or backed up, and the app never holds it. It is kept in
 * StrongBox where the phone has it, else wherever the phone's Keystore keeps
 * keys, which is secure hardware (the TEE) on most phones.
 */
class KeystoreDeviceKey private constructor(
    private val entry: KeyStore.PrivateKeyEntry,
) : DeviceKey {
    override val publicKey: ByteArray = x963(entry.certificate.publicKey as ECPublicKey)

    override fun sign(message: ByteArray): ByteArray = signDer(entry.privateKey, message)

    companion object {
        private const val ALIAS = "river-pilot-direct-device-key"

        /** The key, made the first time. */
        fun loadOrCreate(context: Context): KeystoreDeviceKey {
            val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            (store.getEntry(ALIAS, null) as? KeyStore.PrivateKeyEntry)?.let { return KeystoreDeviceKey(it) }
            val strongBox =
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.P &&
                    context.packageManager.hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)
            try {
                generate(strongBox)
            } catch (unavailable: ProviderException) {
                // StrongBoxUnavailableException, from API 28: the phone said it had StrongBox and has none free.
                if (!strongBox) throw unavailable
                generate(strongBox = false)
            }
            return KeystoreDeviceKey(store.getEntry(ALIAS, null) as KeyStore.PrivateKeyEntry)
        }

        private fun generate(strongBox: Boolean) {
            val spec =
                KeyGenParameterSpec
                    .Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
                    .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                    .setDigests(KeyProperties.DIGEST_SHA256)
                    .apply { if (strongBox && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) setIsStrongBoxBacked(true) }
                    .build()
            KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore").run {
                initialize(spec)
                generateKeyPair()
            }
        }
    }
}

/**
 * The River Pilot computers this phone paired with, in the app's private preferences. None of
 * it is secret; the app is excluded from backups, so it never reaches another
 * phone without the key.
 */
class PairingPreferences(
    context: Context,
) {
    private val preferences = context.getSharedPreferences("river-pilot-direct", Context.MODE_PRIVATE)

    fun loadAll(): List<DirectPairing> {
        val raw = preferences.getString(PAIRINGS, null)
        if (raw != null) {
            val saved =
                runCatching {
                    RiverPilotJson.parseToJsonElement(raw).jsonArray.mapNotNull { entry ->
                        runCatching { DirectPairing.from(entry.jsonObject) }.getOrNull()
                    }
                }.getOrDefault(emptyList()).distinctBy { it.hostId }
            val reconciled = reconcileLegacyChange(saved)
            if (reconciled != saved) saveAll(reconciled)
            return reconciled
        }
        return listOfNotNull(loadLegacy())
    }

    /**
     * Detects when an older single-pairing build cleared or replaced the legacy `pairing` key
     * during a downgrade and reconciles that change into `saved` upon re-upgrade.
     */
    private fun reconcileLegacyChange(saved: List<DirectPairing>): List<DirectPairing> {
        val lastWritten = preferences.getString(PAIRING_SNAPSHOT, null) ?: return saved
        val currentRaw = preferences.getString(PAIRING, null)
        if (currentRaw == lastWritten) return saved
        val previousLegacy =
            runCatching { DirectPairing.from(RiverPilotJson.parseToJsonElement(lastWritten).jsonObject) }.getOrNull()
        val withoutOldLegacy =
            if (previousLegacy != null) saved.filterNot { it.hostId == previousLegacy.hostId } else saved
        if (currentRaw == null) return withoutOldLegacy
        val currentLegacy =
            runCatching { DirectPairing.from(RiverPilotJson.parseToJsonElement(currentRaw).jsonObject) }.getOrNull()
                ?: return withoutOldLegacy
        return (withoutOldLegacy.filterNot { it.hostId == currentLegacy.hostId } + currentLegacy)
    }

    fun saveAll(pairings: List<DirectPairing>) {
        val unique = pairings.distinctBy { it.hostId }
        preferences.edit {
            if (unique.isEmpty()) {
                remove(PAIRINGS)
                remove(PAIRING)
                remove(PAIRING_SNAPSHOT)
            } else {
                val legacy = unique.first().json.toString()
                putString(PAIRINGS, JsonArray(unique.map { it.json }).toString())
                // Keep the legacy single-pairing key populated for clean downgrade compatibility,
                // and record what we wrote so any legacy edit/clear during rollback is reconciled.
                putString(PAIRING, legacy)
                putString(PAIRING_SNAPSHOT, legacy)
            }
        }
    }

    fun load(): DirectPairing? = loadAll().lastOrNull()

    fun save(pairing: DirectPairing) {
        val updated = loadAll().filterNot { it.hostId == pairing.hostId } + pairing
        saveAll(updated)
    }

    fun clear() = saveAll(emptyList())

    private fun loadLegacy(): DirectPairing? =
        preferences.getString(PAIRING, null)?.let { text ->
            runCatching { DirectPairing.from(RiverPilotJson.parseToJsonElement(text).jsonObject) }.getOrNull()
        }

    /**
     * The pairings this phone forgot but has not yet told their River Pilot about (`removing`), kept
     * until each River Pilot has heard. Like the pairing, none of it is secret.
     */
    val removing: RemovalMarks =
        object : RemovalMarks {
            override fun load(): List<DirectPairing> =
                runCatching {
                    RiverPilotJson.parseToJsonElement(preferences.getString(REMOVING, null) ?: return emptyList()).jsonArray.mapNotNull { entry ->
                        runCatching { DirectPairing.from(entry.jsonObject) }.getOrNull()
                    }
                }.getOrDefault(emptyList())

            // Written before anything else of a forgotten pairing goes, so it holds across a crash.
            override fun save(marks: List<DirectPairing>) =
                preferences.edit(commit = true) {
                    if (marks.isEmpty()) remove(REMOVING) else putString(REMOVING, JsonArray(marks.map { it.json }).toString())
                }
        }

    private companion object {
        const val PAIRING = "pairing"
        const val PAIRINGS = "pairings"
        const val PAIRING_SNAPSHOT = "pairing_legacy_snapshot"
        const val REMOVING = "removing"
    }
}
