package ai.river.pilot

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.content.pm.Signature
import android.os.Build
import android.provider.Settings
import androidx.core.net.toUri
import java.io.File
import java.security.MessageDigest

/** Outcome of on-device APK verification before handing the package to `PackageInstaller`. */
sealed interface ApkVerificationResult {
    data object Valid : ApkVerificationResult

    data class Invalid(val reason: String) : ApkVerificationResult
}

/** Signing-certificate digests extracted from an installed package or APK archive. */
internal data class PackageSignerInfo(
    val apkContentsSigners: Set<String>,
    val signingCertificateHistory: Set<String>,
    val hasMultipleSigners: Boolean,
)

/**
 * Platform boundary for verifying and installing an APK update via Android's `PackageInstaller`.
 */
interface ApkInstaller {
    fun verifyApk(apkFile: File, expectedVersionCode: Int): ApkVerificationResult

    fun canRequestPackageInstalls(): Boolean

    fun openInstallPermissionSettings()

    /**
     * Stages and commits [apkFile] into Android's `PackageInstaller`. Invokes [checkActive] while
     * streaming bytes and before commit so cancellation abandons the session cleanly, and invokes
     * [onSessionCreated] right before `session.commit(...)` so callers persist the pending session
     * and nonce atomically before any status broadcast can arrive.
     */
    fun install(
        apkFile: File,
        sessionNonce: String,
        checkActive: () -> Unit = {},
        onSessionCreated: (sessionId: Int) -> Unit,
    )

    fun isSessionAlive(sessionId: Int): Boolean

    fun abandonSession(sessionId: Int)

    fun launchConfirmation(confirmIntent: Intent)

    fun cleanupOrphanedSessions(keepSessionId: Int? = null)
}

/**
 * Verifies a downloaded APK's package name, monotonic version code, and signing certificate
 * (including APK Signature Scheme v3 signing-certificate rotation lineage) against the currently
 * installed River Pilot build, then installs it via Android's `PackageInstaller.Session` without
 * exposing any file URI to other apps.
 */
class AndroidApkInstaller(private val context: Context) : ApkInstaller {
    override fun verifyApk(apkFile: File, expectedVersionCode: Int): ApkVerificationResult {
        if (!apkFile.isFile) {
            return ApkVerificationResult.Invalid("Downloaded update file is missing.")
        }
        val pm = context.packageManager
        val installed =
            try {
                readInstalledPackageInfo(pm, context.packageName)
            } catch (_: Exception) {
                return ApkVerificationResult.Invalid("Could not inspect installed app signature.")
            }
        val archive =
            readArchivePackageInfo(pm, apkFile.absolutePath)
                ?: return ApkVerificationResult.Invalid(
                    "Downloaded update is not a valid Android package."
                )

        return validatePackageMatch(
            expectedPackageName = context.packageName,
            installedVersionCode = versionCodeOf(installed),
            installedSigners = signerInfoOf(installed),
            archivePackageName = archive.packageName,
            archiveVersionCode = versionCodeOf(archive),
            archiveSigners = signerInfoOf(archive),
            expectedVersionCode = expectedVersionCode,
        )
    }

    override fun canRequestPackageInstalls(): Boolean =
        context.packageManager.canRequestPackageInstalls()

    override fun openInstallPermissionSettings() {
        val intent =
            Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    "package:${context.packageName}".toUri(),
                )
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(intent)
    }

    override fun install(
        apkFile: File,
        sessionNonce: String,
        checkActive: () -> Unit,
        onSessionCreated: (sessionId: Int) -> Unit,
    ) {
        checkActive()
        val installer = context.packageManager.packageInstaller
        val params =
            PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
                setAppPackageName(context.packageName)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_REQUIRED)
                }
            }
        val sessionId = installer.createSession(params)
        var committed = false
        try {
            installer.openSession(sessionId).use { session ->
                session.openWrite("river-pilot-android.apk", 0L, apkFile.length()).use { out ->
                    val buffer = ByteArray(16 * 1024)
                    apkFile.inputStream().use { input ->
                        while (true) {
                            checkActive()
                            val read = input.read(buffer)
                            if (read < 0) break
                            if (read > 0) out.write(buffer, 0, read)
                        }
                    }
                    checkActive()
                    session.fsync(out)
                }
                val callback =
                    Intent(context, UpdateInstallReceiver::class.java).apply {
                        action = UpdateInstallReceiver.ACTION_INSTALL_STATUS
                        setPackage(context.packageName)
                        putExtra(UpdateInstallReceiver.EXTRA_NONCE, sessionNonce)
                    }
                val pending =
                    PendingIntent.getBroadcast(
                        context,
                        sessionId,
                        callback,
                        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
                    )
                checkActive()
                onSessionCreated(sessionId)
                session.commit(pending.intentSender)
                committed = true
            }
        } finally {
            if (!committed) {
                runCatching { installer.abandonSession(sessionId) }
            }
        }
    }

    override fun isSessionAlive(sessionId: Int): Boolean =
        sessionId != NO_SESSION &&
            context.packageManager.packageInstaller.getSessionInfo(sessionId) != null

    override fun abandonSession(sessionId: Int) {
        if (sessionId == NO_SESSION) return
        runCatching { context.packageManager.packageInstaller.abandonSession(sessionId) }
    }

    override fun launchConfirmation(confirmIntent: Intent) {
        // Keep the original Intent instance (adding only NEW_TASK) to preserve Android's creator
        // token.
        confirmIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        context.startActivity(confirmIntent)
    }

    override fun cleanupOrphanedSessions(keepSessionId: Int?) {
        val installer = context.packageManager.packageInstaller
        for (info in installer.mySessions) {
            if (info.sessionId == keepSessionId) continue
            if (!info.isActive) {
                runCatching { installer.abandonSession(info.sessionId) }
            }
        }
    }

    private fun readInstalledPackageInfo(pm: PackageManager, packageName: String): PackageInfo {
        val flags = signingFlags()
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            pm.getPackageInfo(packageName, PackageManager.PackageInfoFlags.of(flags.toLong()))
        } else {
            @Suppress("DEPRECATION") pm.getPackageInfo(packageName, flags)
        }
    }

    private fun readArchivePackageInfo(pm: PackageManager, archivePath: String): PackageInfo? {
        val flags = signingFlags()
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            pm.getPackageArchiveInfo(
                archivePath,
                PackageManager.PackageInfoFlags.of(flags.toLong()),
            )
        } else {
            @Suppress("DEPRECATION") pm.getPackageArchiveInfo(archivePath, flags)
        }
    }

    private fun signingFlags(): Int =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            PackageManager.GET_SIGNING_CERTIFICATES
        } else {
            @Suppress("DEPRECATION") PackageManager.GET_SIGNATURES
        }

    private fun versionCodeOf(info: PackageInfo): Long =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            info.longVersionCode
        } else {
            @Suppress("DEPRECATION") info.versionCode.toLong()
        }

    private fun signerInfoOf(info: PackageInfo): PackageSignerInfo {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            val signingInfo = info.signingInfo
            val contents =
                signingInfo?.apkContentsSigners?.mapTo(LinkedHashSet()) {
                    sha256Hex(it.toByteArray())
                } ?: emptySet()
            val history =
                signingInfo?.signingCertificateHistory?.mapTo(LinkedHashSet()) {
                    sha256Hex(it.toByteArray())
                } ?: emptySet()
            return PackageSignerInfo(
                apkContentsSigners = contents,
                signingCertificateHistory = history,
                hasMultipleSigners = signingInfo?.hasMultipleSigners() == true || contents.size > 1,
            )
        }
        @Suppress("DEPRECATION") val legacy: List<Signature> = info.signatures?.toList().orEmpty()
        val digests = legacy.mapTo(LinkedHashSet()) { sha256Hex(it.toByteArray()) }
        return PackageSignerInfo(
            apkContentsSigners = digests,
            signingCertificateHistory = digests,
            hasMultipleSigners = digests.size > 1,
        )
    }

    companion object {
        const val NO_SESSION = -1

        internal fun sha256Hex(bytes: ByteArray): String =
            MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") {
                "%02x".format(it)
            }

        /**
         * Pure comparison of archive metadata and signing digests against the installed build.
         * Single-signer APKs also accept valid APK Signature Scheme v3 rotations where the
         * installed signer appears in the archive's `signingCertificateHistory`; multi-signer APKs
         * require exact set equality.
         */
        internal fun validatePackageMatch(
            expectedPackageName: String,
            installedVersionCode: Long,
            installedSigners: PackageSignerInfo,
            archivePackageName: String?,
            archiveVersionCode: Long,
            archiveSigners: PackageSignerInfo,
            expectedVersionCode: Int,
        ): ApkVerificationResult {
            if (archivePackageName != expectedPackageName) {
                return ApkVerificationResult.Invalid(
                    "Downloaded update is for a different application."
                )
            }
            if (archiveVersionCode != expectedVersionCode.toLong()) {
                return ApkVerificationResult.Invalid(
                    "Downloaded update version did not match release metadata."
                )
            }
            if (archiveVersionCode <= installedVersionCode) {
                return ApkVerificationResult.Invalid(
                    "Downloaded update is not newer than this build."
                )
            }
            val installed = installedSigners.apkContentsSigners
            val archive = archiveSigners.apkContentsSigners
            if (installed.isEmpty() || archive.isEmpty()) {
                return ApkVerificationResult.Invalid(
                    "Downloaded update signing certificate did not match this build."
                )
            }
            val signersMatch =
                if (installedSigners.hasMultipleSigners || archiveSigners.hasMultipleSigners) {
                    archive == installed
                } else {
                    archive == installed ||
                        (archiveSigners.signingCertificateHistory.isNotEmpty() &&
                            installed.all { it in archiveSigners.signingCertificateHistory })
                }
            if (!signersMatch) {
                return ApkVerificationResult.Invalid(
                    "Downloaded update signing certificate did not match this build."
                )
            }
            return ApkVerificationResult.Valid
        }
    }
}
