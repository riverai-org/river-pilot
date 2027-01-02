package ai.river.pilot

import ai.river.pilot.kit.ApkDownloadClient
import ai.river.pilot.kit.AvailableRelease
import ai.river.pilot.kit.PointerCheckResult
import ai.river.pilot.kit.ReleaseMetadataParser
import ai.river.pilot.kit.UpdatePolicy
import ai.river.pilot.kit.UpdateProblem
import ai.river.pilot.kit.UpdateState
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageInstaller
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.IntentCompat
import androidx.core.content.edit
import java.io.File
import java.security.SecureRandom
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Coordinates automatic and manual in-app Android updates from GitHub Releases
 * (`river-pilot-android/latest`), verifying both `SHA256SUMS` and the APK's signing certificate
 * before invoking Android's `PackageInstaller`.
 */
class AppUpdateController(
    private val preferences: SharedPreferences,
    private val cacheDir: File,
    private val scope: CoroutineScope,
    clientFactory: () -> ApkDownloadClient,
    private val installer: ApkInstaller,
    val currentVersionCode: Int,
    val updatesSupported: Boolean,
    private val nowMillis: () -> Long = System::currentTimeMillis,
) {
    private enum class ActiveJobKind {
        Checking,
        Downloading,
    }

    private val client: ApkDownloadClient by lazy(LazyThreadSafetyMode.NONE, clientFactory)

    private val _state =
        MutableStateFlow<UpdateState>(
            if (updatesSupported) UpdateState.Idle else UpdateState.Unsupported
        )
    val state: StateFlow<UpdateState> = _state.asStateFlow()

    var autoCheckEnabled by mutableStateOf(preferences.getBoolean(PREF_AUTO_CHECK, true))
        private set

    var dismissedVersionCode by mutableIntStateOf(preferences.getInt(PREF_DISMISSED_VERSION, 0))
        private set

    private var lastCheckedMillis: Long = preferences.getLong(PREF_LAST_CHECKED, 0L)
    private var lastEtag: String? = preferences.getString(PREF_LAST_ETAG, null)
    private var lastKnownVersionCode: Int = preferences.getInt(PREF_LAST_KNOWN_VERSION, 0)
    private var lastKnownSha256: String? = preferences.getString(PREF_LAST_KNOWN_SHA256, null)
    private var lastFailureMillis: Long = preferences.getLong(PREF_LAST_FAILURE, 0L)
    private var consecutiveFailures: Int = preferences.getInt(PREF_CONSECUTIVE_FAILURES, 0)
    private var retryAfterUntilMillis: Long = preferences.getLong(PREF_RETRY_AFTER_UNTIL, 0L)

    @Volatile private var activeInstallNonce: String? = null
    @Volatile private var activeInstallSessionId: Int = AndroidApkInstaller.NO_SESSION
    @Volatile private var jobGeneration: Long = 0L
    private var pendingConfirmIntent: Intent? = null
    private var isForegrounded: Boolean = true
    private var activeJob: Job? = null
    private var autoCheckJob: Job? = null
    private var activeJobKind: ActiveJobKind? = null
    private val downloadMutex = Mutex()
    private val transitionLock = Any()

    init {
        if (updatesSupported) {
            restorePersistedState()
        }
    }

    /**
     * Performs startup hygiene: cleans stale cached APKs and abandoned PackageInstaller sessions.
     */
    fun start() {
        if (!updatesSupported) return
        scope.launch(Dispatchers.IO) {
            downloadMutex.withLock {
                runCatching { cleanupStaleCache() }
                val keepSession =
                    activeInstallSessionId.takeIf { it != AndroidApkInstaller.NO_SESSION }
                runCatching { installer.cleanupOrphanedSessions(keepSessionId = keepSession) }
            }
        }
        maybeAutoCheck()
    }

    fun onBackgrounded() {
        isForegrounded = false
        stopAutoChecks()
    }

    /**
     * Resumes an update waiting on `REQUEST_INSTALL_PACKAGES` or user confirmation, cleans up
     * stale/dead installer sessions so the UI can never wedge on "Installing", or runs a throttled
     * auto-check.
     */
    fun onForegrounded() {
        isForegrounded = true
        if (!updatesSupported) return
        maybeAutoCheck()
        when (val current = _state.value) {
            is UpdateState.NeedsInstallPermission -> {
                if (installer.canRequestPackageInstalls()) {
                    resumeVerifiedInstall(current.release, File(current.apkPath))
                    return
                }
            }
            is UpdateState.NeedsConfirmation -> {
                if (!installer.isSessionAlive(current.sessionId)) {
                    clearPendingInstall()
                    _state.value = UpdateState.Available(current.release)
                } else if (pendingConfirmIntent != null) {
                    launchPendingConfirmation(current.release)
                }
                return
            }
            is UpdateState.Installing -> {
                val sid = activeInstallSessionId
                val dead = sid != AndroidApkInstaller.NO_SESSION && !installer.isSessionAlive(sid)
                val orphaned = sid == AndroidApkInstaller.NO_SESSION && activeJob?.isActive != true
                if (dead || orphaned) {
                    clearPendingInstall()
                    _state.value = UpdateState.Available(current.release)
                    return
                }
            }
            else -> Unit
        }
    }

    /** Keeps discovery scheduled while foregrounded, including after a failed check. */
    fun maybeAutoCheck() {
        if (!updatesSupported || !isForegrounded || !autoCheckEnabled) return
        stopAutoChecks()
        autoCheckJob =
            scope.launch {
                while (isActive) {
                    // Installation and manual checks own the state until they finish. Waiting for
                    // the state/job avoids polling or replacing an install prompt with discovery.
                    state.first { !blocksAutoCheck(it) }
                    activeJob?.join()
                    if (blocksAutoCheck(state.value) || activeJob?.isActive == true) continue
                    val waitMillis =
                        UpdatePolicy.autoCheckDelayMillis(
                            nowMillis = nowMillis(),
                            lastCheckedMillis = lastCheckedMillis,
                            lastFailureMillis = lastFailureMillis,
                            consecutiveFailures = consecutiveFailures,
                            retryAfterUntilMillis = retryAfterUntilMillis,
                        )
                    if (waitMillis > 0L) {
                        delay(waitMillis)
                        continue // A manual check or clock change may have moved the deadline.
                    }
                    launchCheck(manual = false)
                    activeJob?.join()
                }
            }
    }

    private fun blocksAutoCheck(state: UpdateState): Boolean =
        when (state) {
            is UpdateState.Checking,
            is UpdateState.Downloading,
            is UpdateState.Installing,
            is UpdateState.NeedsConfirmation,
            is UpdateState.NeedsInstallPermission -> true
            else -> false
        }

    private fun stopAutoChecks() {
        autoCheckJob?.cancel()
        autoCheckJob = null
    }

    /** Runs an immediate update check requested by the user in Settings. */
    fun checkNow() {
        if (!updatesSupported) return
        if (activeJob?.isActive == true) return
        when (_state.value) {
            is UpdateState.Downloading,
            is UpdateState.Installing,
            is UpdateState.NeedsConfirmation -> return
            else -> Unit
        }
        launchCheck(manual = true)
    }

    fun setAutoCheck(enabled: Boolean) {
        autoCheckEnabled = enabled
        preferences.edit { putBoolean(PREF_AUTO_CHECK, enabled) }
        if (enabled) maybeAutoCheck() else stopAutoChecks()
    }

    /**
     * Hides the home-screen banner for the currently offered version without disabling Settings.
     */
    fun dismissBanner() {
        val version =
            when (val current = _state.value) {
                is UpdateState.Available -> current.release.versionCode
                is UpdateState.NeedsInstallPermission -> current.release.versionCode
                is UpdateState.Failed -> current.release?.versionCode ?: return
                else -> return
            }
        dismissedVersionCode = version
        preferences.edit { putInt(PREF_DISMISSED_VERSION, version) }
    }

    /** Whether the home screen should display the update banner for [current]. */
    fun shouldShowBanner(
        current: UpdateState = _state.value,
        dismissed: Int = dismissedVersionCode,
    ): Boolean =
        when (current) {
            is UpdateState.Available -> current.release.versionCode != dismissed
            is UpdateState.NeedsInstallPermission -> current.release.versionCode != dismissed
            is UpdateState.Failed -> current.release?.let { it.versionCode != dismissed } == true
            is UpdateState.Downloading,
            is UpdateState.NeedsConfirmation,
            is UpdateState.Installing -> true
            else -> false
        }

    /** Cancels an active download and returns to [UpdateState.Available]. */
    fun cancelDownload() {
        synchronized(transitionLock) {
            val downloading = _state.value as? UpdateState.Downloading ?: return
            if (activeJobKind == ActiveJobKind.Downloading) {
                val prev = activeJob
                jobGeneration += 1
                activeJob = null
                activeJobKind = null
                prev?.cancel()
            }
            _state.value = UpdateState.Available(downloading.release)
        }
    }

    /**
     * Downloads, checksum-verifies, signature-verifies, and starts installing the available
     * release, opens Android's unknown-app-sources permission screen if needed, or relaunches a
     * pending confirmation prompt. Cancels any in-flight background refresh check so tapping Update
     * always responds on the next frame.
     */
    fun downloadAndInstall() {
        if (!updatesSupported) return
        when (val current = _state.value) {
            is UpdateState.NeedsConfirmation -> {
                if (!installer.isSessionAlive(current.sessionId)) {
                    clearPendingInstall()
                    _state.value = UpdateState.Available(current.release)
                    startDownloadJob(current.release)
                } else if (pendingConfirmIntent != null) {
                    launchPendingConfirmation(current.release)
                } else {
                    installer.abandonSession(current.sessionId)
                    clearPendingInstall()
                    _state.value = UpdateState.Available(current.release)
                    startDownloadJob(current.release)
                }
                return
            }
            is UpdateState.NeedsInstallPermission -> {
                clearDismissedIfMatches(current.release.versionCode)
                if (installer.canRequestPackageInstalls()) {
                    resumeVerifiedInstall(current.release, File(current.apkPath))
                } else {
                    openPermissionSettingsOrFail(current.release)
                }
                return
            }
            is UpdateState.Available -> {
                clearDismissedIfMatches(current.release.versionCode)
                startDownloadJob(current.release)
            }
            is UpdateState.Failed -> {
                val release = current.release ?: return
                clearDismissedIfMatches(release.versionCode)
                startDownloadJob(release)
            }
            else -> Unit
        }
    }

    /** Handles callbacks from [UpdateInstallReceiver] after `PackageInstaller.Session.commit`. */
    fun onInstallResult(intent: Intent) {
        val nonce = intent.getStringExtra(UpdateInstallReceiver.EXTRA_NONCE)
        val expectedNonce = activeInstallNonce
        if (nonce == null || nonce != expectedNonce) return
        val release =
            when (val current = _state.value) {
                is UpdateState.Installing -> current.release
                is UpdateState.NeedsConfirmation -> current.release
                else -> null
            }
        val status =
            intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
        when (status) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirm =
                    IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java)
                if (confirm == null || release == null) {
                    clearPendingInstall()
                    _state.value =
                        UpdateState.Failed("Could not open Android's installer prompt.", release)
                    return
                }
                val sid =
                    intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, activeInstallSessionId)
                if (sid != AndroidApkInstaller.NO_SESSION) {
                    activeInstallSessionId = sid
                }
                pendingConfirmIntent = confirm
                _state.value = UpdateState.NeedsConfirmation(release, activeInstallSessionId)
                if (isForegrounded) {
                    launchPendingConfirmation(release)
                }
            }
            PackageInstaller.STATUS_SUCCESS -> {
                val version = release?.versionCode
                clearPendingInstall()
                if (version != null) deleteCachedApk(version)
                _state.value = UpdateState.Idle
            }
            PackageInstaller.STATUS_FAILURE_ABORTED -> {
                // User cancelled the Android install dialog; keep the verified APK cached.
                clearPendingInstall()
                _state.value =
                    if (release != null) UpdateState.Available(release) else UpdateState.Idle
            }
            else -> {
                val version = release?.versionCode
                clearPendingInstall()
                if (version != null) deleteCachedApk(version)
                _state.value = UpdateState.Failed(userFacingInstallError(status), release)
            }
        }
    }

    fun close() {
        stopAutoChecks()
        jobGeneration += 1
        activeJob?.cancel()
        activeJob = null
        activeJobKind = null
        pendingConfirmIntent = null
    }

    private fun restorePersistedState() {
        // Restore any live pending install session across process death as NeedsConfirmation (never
        // Installing): Android sends STATUS_PENDING_USER_ACTION only once at commit and the confirm
        // intent cannot be persisted, so restoring NeedsConfirmation lets the user tap Continue to
        // abandon the orphaned session and reinstall cleanly from the verified cached APK (while
        // still accepting an in-flight STATUS_PENDING_USER_ACTION broadcast if it arrives late).
        val pendingNonce = preferences.getString(PREF_PENDING_NONCE, null)
        val pendingVersion = preferences.getInt(PREF_PENDING_VERSION, 0)
        val pendingSha = preferences.getString(PREF_PENDING_SHA256, null)
        val pendingSession =
            preferences.getInt(PREF_PENDING_SESSION_ID, AndroidApkInstaller.NO_SESSION)
        if (pendingNonce != null && pendingVersion > currentVersionCode && pendingSha != null) {
            if (installer.isSessionAlive(pendingSession)) {
                val release =
                    AvailableRelease(pendingVersion, pendingSha, client.apkUrl(pendingVersion))
                activeInstallNonce = pendingNonce
                activeInstallSessionId = pendingSession
                _state.value = UpdateState.NeedsConfirmation(release, pendingSession)
                return
            } else {
                clearPendingInstall()
            }
        } else if (pendingNonce != null) {
            clearPendingInstall()
        }

        // Restore a previously discovered newer release so cold restarts within the hourly throttle
        // keep showing the update banner and Settings action without needing a network call.
        if (lastKnownVersionCode > currentVersionCode && !lastKnownSha256.isNullOrEmpty()) {
            val sha = lastKnownSha256!!
            val release =
                AvailableRelease(lastKnownVersionCode, sha, client.apkUrl(lastKnownVersionCode))
            _state.value = UpdateState.Available(release)
        } else if (
            lastKnownVersionCode > 0 &&
                lastKnownVersionCode <= currentVersionCode &&
                lastKnownSha256 != null
        ) {
            lastKnownSha256 = null
            saveCheckMetadata()
        }
    }

    private fun startDownloadJob(release: AvailableRelease) {
        if (activeJob?.isActive == true) {
            if (activeJobKind == ActiveJobKind.Checking) {
                activeJob?.cancel()
                activeJob = null
                activeJobKind = null
            } else {
                return
            }
        }
        val myGen = ++jobGeneration
        activeJobKind = ActiveJobKind.Downloading
        _state.value = UpdateState.Downloading(release, downloadedBytes = 0L, totalBytes = null)
        activeJob =
            scope.launch {
                try {
                    downloadMutex.withLock {
                        ensureActive()
                        runDownloadAndInstall(release, myGen)
                    }
                } finally {
                    if (myGen == jobGeneration) {
                        activeJob = null
                        activeJobKind = null
                    }
                }
            }
    }

    private fun launchCheck(manual: Boolean) {
        val previous = _state.value
        if (manual || previous !is UpdateState.Available) {
            _state.value = UpdateState.Checking
        }
        val myGen = ++jobGeneration
        activeJobKind = ActiveJobKind.Checking
        activeJob =
            scope.launch {
                val now = nowMillis()
                try {
                    // Only send If-None-Match when we also know the version code that ETag
                    // represented.
                    val conditionalEtag = lastEtag?.takeIf { lastKnownVersionCode > 0 }
                    val pointer = client.fetchLatestPointer(conditionalEtag)
                    val (resolvedVersion, resolvedEtag, reusableSha) =
                        when (pointer) {
                            PointerCheckResult.NotModified ->
                                Triple(lastKnownVersionCode, lastEtag, lastKnownSha256)
                            is PointerCheckResult.Latest -> {
                                val cachedSha =
                                    if (pointer.versionCode == lastKnownVersionCode) lastKnownSha256
                                    else null
                                Triple(pointer.versionCode, pointer.etag, cachedSha)
                            }
                        }

                    if (resolvedVersion <= currentVersionCode) {
                        lastEtag = resolvedEtag
                        lastKnownVersionCode = resolvedVersion
                        lastKnownSha256 = null
                        lastCheckedMillis = now
                        consecutiveFailures = 0
                        lastFailureMillis = 0L
                        retryAfterUntilMillis = 0L
                        saveCheckMetadata()
                        if (myGen == jobGeneration) _state.value = UpdateState.UpToDate
                        return@launch
                    }

                    val sha256 = reusableSha ?: client.fetchSha256Sums(resolvedVersion)
                    lastEtag = resolvedEtag
                    lastKnownVersionCode = resolvedVersion
                    lastKnownSha256 = sha256
                    lastCheckedMillis = now
                    consecutiveFailures = 0
                    lastFailureMillis = 0L
                    retryAfterUntilMillis = 0L
                    saveCheckMetadata()
                    if (myGen == jobGeneration) {
                        _state.value =
                            UpdateState.Available(
                                AvailableRelease(
                                    versionCode = resolvedVersion,
                                    sha256 = sha256,
                                    apkUrl = client.apkUrl(resolvedVersion),
                                )
                            )
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: UpdateProblem) {
                    recordFailure(now, e.retryAfterMillis)
                    if (myGen == jobGeneration) {
                        if (manual) {
                            _state.value =
                                UpdateState.Failed(e.message ?: "Could not check for updates.")
                        } else if (previous is UpdateState.Available) {
                            _state.value = previous
                        } else {
                            _state.value = UpdateState.Idle
                        }
                    }
                } catch (_: Exception) {
                    recordFailure(now, retryAfterMillis = null)
                    if (myGen == jobGeneration) {
                        if (manual) {
                            _state.value = UpdateState.Failed("Could not check for updates.")
                        } else if (previous is UpdateState.Available) {
                            _state.value = previous
                        } else {
                            _state.value = UpdateState.Idle
                        }
                    }
                } finally {
                    if (myGen == jobGeneration) {
                        activeJob = null
                        activeJobKind = null
                        // A manual success can shorten a pending retry delay by several hours.
                        if (manual) maybeAutoCheck()
                    }
                }
            }
    }

    private fun recordFailure(now: Long, retryAfterMillis: Long?) {
        consecutiveFailures += 1
        lastFailureMillis = now
        retryAfterUntilMillis =
            if (retryAfterMillis != null && retryAfterMillis > 0L) now + retryAfterMillis else 0L
        saveCheckMetadata()
    }

    private suspend fun runDownloadAndInstall(release: AvailableRelease, myGen: Long) {
        val job = currentCoroutineContext().job
        if (myGen == jobGeneration) {
            _state.value = UpdateState.Downloading(release, downloadedBytes = 0L, totalBytes = null)
        }
        try {
            val apkFile =
                client.downloadVerifiedApk(release, cacheDir) { downloaded, total ->
                    synchronized(transitionLock) {
                        if (myGen == jobGeneration && job.isActive) {
                            _state.value = UpdateState.Downloading(release, downloaded, total)
                        }
                    }
                }
            verifyAndStartInstall(release, apkFile, myGen)
        } catch (e: CancellationException) {
            throw e
        } catch (e: UpdateProblem) {
            if (myGen == jobGeneration) {
                _state.value =
                    UpdateState.Failed(e.message ?: "Could not download update.", release)
            }
        } catch (_: Exception) {
            if (myGen == jobGeneration) {
                _state.value = UpdateState.Failed("Could not download update.", release)
            }
        }
    }

    private fun clearDismissedIfMatches(versionCode: Int) {
        if (dismissedVersionCode == versionCode) {
            dismissedVersionCode = 0
            preferences.edit { remove(PREF_DISMISSED_VERSION) }
        }
    }

    private fun resumeVerifiedInstall(release: AvailableRelease, apkFile: File) {
        if (activeJob?.isActive == true && activeJobKind == ActiveJobKind.Downloading) return
        if (activeJob?.isActive == true && activeJobKind == ActiveJobKind.Checking) {
            activeJob?.cancel()
            activeJob = null
            activeJobKind = null
        }
        val myGen = ++jobGeneration
        activeJobKind = ActiveJobKind.Downloading
        activeJob =
            scope.launch {
                try {
                    downloadMutex.withLock {
                        ensureActive()
                        val stillIntact =
                            withContext(Dispatchers.IO) {
                                ReleaseMetadataParser.verifyFileSha256(apkFile, release.sha256)
                            }
                        if (!stillIntact) {
                            withContext(Dispatchers.IO) { apkFile.delete() }
                            runDownloadAndInstall(release, myGen)
                            return@withLock
                        }
                        verifyAndStartInstall(release, apkFile, myGen)
                    }
                } finally {
                    if (myGen == jobGeneration) {
                        activeJob = null
                        activeJobKind = null
                    }
                }
            }
    }

    private suspend fun verifyAndStartInstall(
        release: AvailableRelease,
        apkFile: File,
        myGen: Long,
    ) {
        val job = currentCoroutineContext().job
        val checkActive = {
            if (myGen != jobGeneration || !job.isActive) {
                throw CancellationException("Update cancelled before commit")
            }
        }
        checkActive()
        val verification =
            withContext(Dispatchers.IO) { installer.verifyApk(apkFile, release.versionCode) }
        checkActive()
        if (verification is ApkVerificationResult.Invalid) {
            withContext(Dispatchers.IO) { apkFile.delete() }
            if (myGen == jobGeneration) {
                _state.value = UpdateState.Failed(verification.reason, release)
            }
            return
        }
        if (!installer.canRequestPackageInstalls()) {
            if (myGen == jobGeneration) {
                _state.value = UpdateState.NeedsInstallPermission(release, apkFile.absolutePath)
                openPermissionSettingsOrFail(release)
            }
            return
        }
        val nonce = generateNonce()
        var committedSessionId = AndroidApkInstaller.NO_SESSION
        pendingConfirmIntent = null
        try {
            withContext(Dispatchers.IO) {
                installer.install(apkFile, nonce, checkActive = checkActive) { sessionId ->
                    synchronized(transitionLock) {
                        checkActive()
                        committedSessionId = sessionId
                        activeInstallNonce = nonce
                        activeInstallSessionId = sessionId
                        persistPendingInstall(sessionId, nonce, release)
                        _state.value = UpdateState.Installing(release)
                    }
                }
            }
        } catch (e: CancellationException) {
            if (committedSessionId != AndroidApkInstaller.NO_SESSION) {
                installer.abandonSession(committedSessionId)
                clearPendingInstall()
            }
            synchronized(transitionLock) {
                if (myGen == jobGeneration && _state.value is UpdateState.Installing) {
                    _state.value = UpdateState.Available(release)
                }
            }
            throw e
        } catch (_: Exception) {
            if (committedSessionId != AndroidApkInstaller.NO_SESSION) {
                installer.abandonSession(committedSessionId)
            }
            clearPendingInstall()
            if (myGen == jobGeneration) {
                _state.value = UpdateState.Failed("Could not start update installation.", release)
            }
        }
    }

    private fun openPermissionSettingsOrFail(release: AvailableRelease) {
        runCatching { installer.openInstallPermissionSettings() }
            .onFailure {
                _state.value =
                    UpdateState.Failed("Could not open Android's app install settings.", release)
            }
    }

    private fun launchPendingConfirmation(release: AvailableRelease) {
        val confirm = pendingConfirmIntent ?: return
        runCatching { installer.launchConfirmation(confirm) }
            .onFailure {
                clearPendingInstall()
                _state.value =
                    UpdateState.Failed("Could not open Android's installer prompt.", release)
            }
    }

    private fun persistPendingInstall(sessionId: Int, nonce: String, release: AvailableRelease) {
        // commit = true so the pending session is durable before PackageInstaller broadcasts.
        preferences.edit(commit = true) {
            putInt(PREF_PENDING_SESSION_ID, sessionId)
            putString(PREF_PENDING_NONCE, nonce)
            putInt(PREF_PENDING_VERSION, release.versionCode)
            putString(PREF_PENDING_SHA256, release.sha256)
        }
    }

    private fun clearPendingInstall() {
        activeInstallNonce = null
        activeInstallSessionId = AndroidApkInstaller.NO_SESSION
        pendingConfirmIntent = null
        preferences.edit {
            remove(PREF_PENDING_SESSION_ID)
            remove(PREF_PENDING_NONCE)
            remove(PREF_PENDING_VERSION)
            remove(PREF_PENDING_SHA256)
        }
    }

    private fun saveCheckMetadata() {
        preferences.edit {
            putLong(PREF_LAST_CHECKED, lastCheckedMillis)
            putInt(PREF_LAST_KNOWN_VERSION, lastKnownVersionCode)
            putLong(PREF_LAST_FAILURE, lastFailureMillis)
            putInt(PREF_CONSECUTIVE_FAILURES, consecutiveFailures)
            putLong(PREF_RETRY_AFTER_UNTIL, retryAfterUntilMillis)
            if (lastEtag != null) putString(PREF_LAST_ETAG, lastEtag) else remove(PREF_LAST_ETAG)
            if (lastKnownSha256 != null) putString(PREF_LAST_KNOWN_SHA256, lastKnownSha256)
            else remove(PREF_LAST_KNOWN_SHA256)
        }
    }

    private fun cleanupStaleCache() {
        val files = cacheDir.listFiles() ?: return
        val versionRegex = Regex("""^river-pilot-android-([1-9][0-9]*)\.apk$""")
        for (file in files) {
            val match = versionRegex.matchEntire(file.name)
            val cachedVersion = match?.groupValues?.get(1)?.toIntOrNull()
            if (cachedVersion == null || cachedVersion <= currentVersionCode) {
                file.delete()
            }
        }
    }

    private fun deleteCachedApk(versionCode: Int) {
        val file = File(cacheDir, "river-pilot-android-$versionCode.apk")
        if (file.exists()) file.delete()
    }

    companion object {
        internal const val PREFS_NAME = "river-pilot"
        internal const val CACHE_SUBDIR = "river-pilot-updates"
        private const val PREF_AUTO_CHECK = "updatesAutoCheck"
        private const val PREF_DISMISSED_VERSION = "updatesDismissedVersion"
        private const val PREF_LAST_CHECKED = "updatesLastCheckedMillis"
        private const val PREF_LAST_ETAG = "updatesLastEtag"
        private const val PREF_LAST_KNOWN_VERSION = "updatesLastKnownVersion"
        private const val PREF_LAST_KNOWN_SHA256 = "updatesLastKnownSha256"
        private const val PREF_LAST_FAILURE = "updatesLastFailureMillis"
        private const val PREF_CONSECUTIVE_FAILURES = "updatesConsecutiveFailures"
        private const val PREF_RETRY_AFTER_UNTIL = "updatesRetryAfterUntilMillis"
        private const val PREF_PENDING_SESSION_ID = "updatesPendingSessionId"
        private const val PREF_PENDING_NONCE = "updatesPendingNonce"
        private const val PREF_PENDING_VERSION = "updatesPendingVersion"
        private const val PREF_PENDING_SHA256 = "updatesPendingSha256"
        private val random = SecureRandom()

        private fun generateNonce(): String {
            val bytes = ByteArray(16)
            random.nextBytes(bytes)
            return bytes.joinToString("") { "%02x".format(it) }
        }

        /**
         * Handles an install-status broadcast when Android wakes a fresh process without a running
         * `AppModel` (for instance `STATUS_SUCCESS` right after self-update). Validates the
         * persisted nonce and cleans up state/cache without starting relay or Iroh connections.
         */
        internal fun handleColdBroadcast(context: Context, intent: Intent) {
            val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            val expectedNonce = prefs.getString(PREF_PENDING_NONCE, null) ?: return
            val nonce = intent.getStringExtra(UpdateInstallReceiver.EXTRA_NONCE)
            if (nonce != expectedNonce) return
            val pendingVersion = prefs.getInt(PREF_PENDING_VERSION, 0)
            val status =
                intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
            when (status) {
                PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                    val confirm =
                        IntentCompat.getParcelableExtra(
                            intent,
                            Intent.EXTRA_INTENT,
                            Intent::class.java,
                        )
                    if (confirm != null) {
                        runCatching {
                            confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                            context.startActivity(confirm)
                        }
                    }
                }
                PackageInstaller.STATUS_FAILURE_ABORTED -> {
                    prefs.edit {
                        remove(PREF_PENDING_SESSION_ID)
                        remove(PREF_PENDING_NONCE)
                        remove(PREF_PENDING_VERSION)
                        remove(PREF_PENDING_SHA256)
                    }
                }
                else -> {
                    prefs.edit {
                        remove(PREF_PENDING_SESSION_ID)
                        remove(PREF_PENDING_NONCE)
                        remove(PREF_PENDING_VERSION)
                        remove(PREF_PENDING_SHA256)
                    }
                    if (pendingVersion > 0) {
                        File(
                                File(context.cacheDir, CACHE_SUBDIR),
                                "river-pilot-android-$pendingVersion.apk",
                            )
                            .delete()
                    }
                }
            }
        }

        internal fun userFacingInstallError(status: Int): String =
            when (status) {
                PackageInstaller.STATUS_FAILURE_BLOCKED ->
                    "Update was blocked by this phone's policy."
                PackageInstaller.STATUS_FAILURE_CONFLICT ->
                    "Update conflicted with the installed build's signature."
                PackageInstaller.STATUS_FAILURE_INCOMPATIBLE ->
                    "Update is not compatible with this phone."
                PackageInstaller.STATUS_FAILURE_INVALID -> "Update package was invalid."
                PackageInstaller.STATUS_FAILURE_STORAGE ->
                    "Not enough storage space to install the update."
                else -> "Update could not be installed."
            }
    }
}
