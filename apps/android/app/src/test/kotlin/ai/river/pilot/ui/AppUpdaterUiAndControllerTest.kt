package ai.river.pilot.ui

import ai.river.pilot.AndroidApkInstaller
import ai.river.pilot.ApkInstaller
import ai.river.pilot.ApkVerificationResult
import ai.river.pilot.AppModel
import ai.river.pilot.AppUpdateController
import ai.river.pilot.PackageSignerInfo
import ai.river.pilot.PairingPreferences
import ai.river.pilot.RiverPilotApplication
import ai.river.pilot.UpdateInstallReceiver
import ai.river.pilot.kit.ApkDownloadClient
import ai.river.pilot.kit.AvailableRelease
import ai.river.pilot.kit.Capabilities
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PointerCheckResult
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.UpdatePolicy
import ai.river.pilot.kit.UpdateState
import ai.river.pilot.kit.WebSocketConnection
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.graphics.Bitmap
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import java.io.File
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = RiverPilotApplication::class, qualifiers = "w411dp-h891dp")
class AppUpdaterUiAndControllerTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as RiverPilotApplication

    private val macId = "83ab6e39-a99e-4611-b8a1-aa01cabb3f9e"
    private val epMac =
        RiverPilotAddress.Iroh(
            "a".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.1:7842"),
        )
    private val macPairing = DirectPairing(null, epMac, macId, "Studio Mac", "dev-mac")

    @After
    fun tearDown() {
        app.modelOverride = null
        runBlocking { for (model in models) model.close() }
        models.clear()
    }

    private fun track(model: AppModel): AppModel = model.also { models.add(it) }

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    private fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    private fun relayServingMac(): RelayClient =
        RelayClient(
            url = "wss://fixture.invalid/client",
            opener = {
                object : WebSocketConnection {
                    val incoming = Channel<String>(Channel.UNLIMITED)

                    init {
                        incoming.trySend(
                            buildJsonObject {
                                    put("type", "hosts")
                                    putJsonArray("hosts") {
                                        add(
                                            buildJsonObject {
                                                put("id", macId)
                                                put("name", "Studio Mac")
                                                put("protocol", 1)
                                                put("version", "1.0")
                                            }
                                        )
                                    }
                                }
                                .toString()
                        )
                    }

                    override suspend fun send(text: String) {
                        val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
                        if (frame["type"]?.jsonPrimitive?.content != "call") return
                        val id = frame["id"]?.jsonPrimitive?.long ?: return
                        val call = frame["call"]?.jsonPrimitive?.content ?: return
                        val result =
                            when (call) {
                                "snapshot" ->
                                    RiverPilotJson.parseToJsonElement(
                                        RiverPilotJson.encodeToString(
                                            Snapshot(
                                                threads = emptyList(),
                                                items = emptyList(),
                                                queued = emptyList(),
                                                alerts = emptyMap(),
                                                capabilities = Capabilities(sidebarOrder = true),
                                            )
                                        )
                                    )
                                else -> buildJsonObject {}
                            }
                        incoming.trySend(
                            buildJsonObject {
                                    put("type", "result")
                                    put("host", macId)
                                    put("id", id)
                                    put("result", result)
                                }
                                .toString()
                        )
                    }

                    override suspend fun receive(): String = incoming.receive()

                    override suspend fun ping() = Unit

                    override fun close() {
                        incoming.close()
                    }
                }
            },
            dispatcher = Dispatchers.Default.limitedParallelism(1),
        )

    private class FakeDownloadClient(
        var latestVersion: Int = 6,
        var etag: String = "\"etag-6\"",
        var apkPayload: ByteArray = "signed-apk-bytes".toByteArray(),
        var pointerGate: CompletableDeferred<Unit>? = null,
    ) : ApkDownloadClient {
        var pointerCalls = 0
        var shaCalls = 0
        var downloadCalls = 0
        val seenEtags = mutableListOf<String?>()

        private fun digest(): String =
            MessageDigest.getInstance("SHA-256").digest(apkPayload).joinToString("") {
                "%02x".format(it)
            }

        override suspend fun fetchLatestPointer(savedEtag: String?): PointerCheckResult {
            pointerCalls += 1
            seenEtags += savedEtag
            pointerGate?.await()
            return if (savedEtag != null && savedEtag == etag) {
                PointerCheckResult.NotModified
            } else {
                PointerCheckResult.Latest(latestVersion, etag)
            }
        }

        override suspend fun fetchSha256Sums(versionCode: Int): String {
            shaCalls += 1
            return digest()
        }

        override suspend fun downloadVerifiedApk(
            release: AvailableRelease,
            cacheDir: File,
            onProgress: (downloadedBytes: Long, totalBytes: Long?) -> Unit,
        ): File {
            downloadCalls += 1
            cacheDir.mkdirs()
            val out = File(cacheDir, "river-pilot-android-${release.versionCode}.apk")
            out.writeBytes(apkPayload)
            onProgress(apkPayload.size.toLong(), apkPayload.size.toLong())
            return out
        }

        override fun apkUrl(versionCode: Int): String =
            "https://github.com/riverai-org/river-pilot/releases/download/river-pilot-android/$versionCode/river-pilot-android.apk"
    }

    private class FakeApkInstaller(
        var verification: ApkVerificationResult = ApkVerificationResult.Valid,
        var canInstall: Boolean = true,
        var throwOnPermissionSettings: Boolean = false,
        var sessionAlive: Boolean = true,
    ) : ApkInstaller {
        var openedPermissionSettings = 0
        var installedNonce: String? = null
        var nextSessionId: Int = 42
        var installedSessionId: Int = AndroidApkInstaller.NO_SESSION
        var installedFile: File? = null
        var launchedConfirmations = 0
        var abandonedSessions = mutableListOf<Int>()
        var keptSessionsOnCleanup = mutableListOf<Int?>()
        var onBeforeCommit: (() -> Unit)? = null
        var commitCount = 0

        override fun verifyApk(apkFile: File, expectedVersionCode: Int): ApkVerificationResult =
            verification

        override fun canRequestPackageInstalls(): Boolean = canInstall

        override fun openInstallPermissionSettings() {
            openedPermissionSettings += 1
            if (throwOnPermissionSettings) {
                throw ActivityNotFoundException("No unknown-sources settings activity")
            }
        }

        override fun install(
            apkFile: File,
            sessionNonce: String,
            checkActive: () -> Unit,
            onSessionCreated: (sessionId: Int) -> Unit,
        ) {
            val sid = nextSessionId++
            var committed = false
            try {
                checkActive()
                onBeforeCommit?.invoke()
                checkActive()
                onSessionCreated(sid)
                installedFile = apkFile
                installedNonce = sessionNonce
                installedSessionId = sid
                sessionAlive = true
                commitCount += 1
                committed = true
            } finally {
                if (!committed) {
                    abandonedSessions += sid
                }
            }
        }

        override fun isSessionAlive(sessionId: Int): Boolean =
            sessionAlive && sessionId == installedSessionId

        override fun abandonSession(sessionId: Int) {
            abandonedSessions += sessionId
            if (sessionId == installedSessionId) sessionAlive = false
        }

        override fun launchConfirmation(confirmIntent: Intent) {
            launchedConfirmations += 1
        }

        override fun cleanupOrphanedSessions(keepSessionId: Int?) {
            keptSessionsOnCleanup += keepSessionId
            if (
                installedSessionId != AndroidApkInstaller.NO_SESSION &&
                    installedSessionId != keepSessionId
            ) {
                abandonSession(installedSessionId)
            }
        }
    }

    @Test
    fun packageMatchValidationEnforcesPackageVersionSignersAndV3RotationLineage() {
        val certA = "a".repeat(64)
        val certB = "b".repeat(64)
        val certC = "c".repeat(64)
        val singleA = PackageSignerInfo(setOf(certA), setOf(certA), hasMultipleSigners = false)
        val singleB = PackageSignerInfo(setOf(certB), setOf(certB), hasMultipleSigners = false)
        val rotatedAtoB =
            PackageSignerInfo(setOf(certB), setOf(certA, certB), hasMultipleSigners = false)
        val rotatedCtoB =
            PackageSignerInfo(setOf(certB), setOf(certC, certB), hasMultipleSigners = false)
        val multiAB =
            PackageSignerInfo(setOf(certA, certB), setOf(certA, certB), hasMultipleSigners = true)
        val multiAC =
            PackageSignerInfo(setOf(certA, certC), setOf(certA, certC), hasMultipleSigners = true)
        val empty = PackageSignerInfo(emptySet(), emptySet(), hasMultipleSigners = false)

        // Exact same signer.
        assertEquals(
            ApkVerificationResult.Valid,
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                singleA,
                "ai.river.pilot",
                6L,
                singleA,
                6,
            ),
        )
        // Valid APK Signature Scheme v3 rotation from certA -> certB (certA in archive history).
        assertEquals(
            ApkVerificationResult.Valid,
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                singleA,
                "ai.river.pilot",
                6L,
                rotatedAtoB,
                6,
            ),
        )
        // Unrelated rotation lineage (certC -> certB) must be rejected.
        assertTrue(
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                singleA,
                "ai.river.pilot",
                6L,
                rotatedCtoB,
                6,
            ) is ApkVerificationResult.Invalid
        )
        // Multi-signer APKs require exact set equality.
        assertEquals(
            ApkVerificationResult.Valid,
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                multiAB,
                "ai.river.pilot",
                6L,
                multiAB,
                6,
            ),
        )
        assertTrue(
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                multiAB,
                "ai.river.pilot",
                6L,
                multiAC,
                6,
            ) is ApkVerificationResult.Invalid
        )
        // Wrong package, version mismatch, downgrade, different signer, empty signers.
        assertTrue(
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                singleA,
                "com.evil.app",
                6L,
                singleA,
                6,
            ) is ApkVerificationResult.Invalid
        )
        assertTrue(
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                singleA,
                "ai.river.pilot",
                7L,
                singleA,
                6,
            ) is ApkVerificationResult.Invalid
        )
        assertTrue(
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                singleA,
                "ai.river.pilot",
                5L,
                singleA,
                5,
            ) is ApkVerificationResult.Invalid
        )
        assertTrue(
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                singleA,
                "ai.river.pilot",
                6L,
                singleB,
                6,
            ) is ApkVerificationResult.Invalid
        )
        assertTrue(
            AndroidApkInstaller.validatePackageMatch(
                "ai.river.pilot",
                5L,
                empty,
                "ai.river.pilot",
                6L,
                singleA,
                6,
            ) is ApkVerificationResult.Invalid
        )
    }

    @Test
    fun coldStartRestoresDiscoveredUpdateWithinThrottleAnd304UpdatesStateWhenAlreadyInstalled() {
        val clock = AtomicLong(10_000_000L)
        val client = FakeDownloadClient(latestVersion = 6, etag = "\"etag-6\"")
        val installer = FakeApkInstaller()

        val first =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                    updateNowMillis = clock::get,
                )
            )
        compose.runOnUiThread { first.updates.start() }
        settled { first.updates.state.value is UpdateState.Available }
        assertEquals(1, client.pointerCalls)

        // Simulate cold restart 1 minute later (inside 4-hour throttle): Available is restored
        // immediately from saved preferences without hitting the network.
        clock.addAndGet(60_000L)
        val second =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                    updateNowMillis = clock::get,
                )
            )
        assertTrue(second.updates.state.value is UpdateState.Available)
        assertEquals(6, (second.updates.state.value as UpdateState.Available).release.versionCode)
        compose.runOnUiThread { second.updates.start() }
        ShadowLooper.idleMainLooper()
        assertEquals(1, client.pointerCalls)

        // After updating the app to v6, a 304 Not Modified after 4 hours reports UpToDate and
        // startup cleans up the stale cached v6 APK.
        val cacheDir = File(app.cacheDir, AppUpdateController.CACHE_SUBDIR).apply { mkdirs() }
        val staleV6 = File(cacheDir, "river-pilot-android-6.apk").apply { writeText("old") }
        val futureV7 = File(cacheDir, "river-pilot-android-7.apk").apply { writeText("new") }
        clock.addAndGet(UpdatePolicy.CHECK_INTERVAL_MILLIS)
        val upgraded =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 6,
                    updateNowMillis = clock::get,
                )
            )
        assertEquals(UpdateState.Idle, upgraded.updates.state.value)
        compose.runOnUiThread { upgraded.updates.start() }
        settled { upgraded.updates.state.value == UpdateState.UpToDate && !staleV6.exists() }
        assertEquals("\"etag-6\"", client.seenEtags.last())
        assertTrue("Newer cached APK must be preserved", futureV7.exists())
        futureV7.delete()
    }

    @Test
    fun pendingInstallRecoversAfterProcessDeathAndColdReceiverDoesNotBootAppModel() {
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = true, sessionAlive = true)
        val first =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { first.updates.checkNow() }
        settled { first.updates.state.value is UpdateState.Available }
        compose.runOnUiThread { first.updates.downloadAndInstall() }
        settled { first.updates.state.value is UpdateState.Installing }
        val firstNonce = installer.installedNonce!!
        val firstSessionId = installer.installedSessionId

        // Deliver STATUS_PENDING_USER_ACTION while backgrounded BEFORE process death (so Android
        // will never redeliver it after restart, and the in-memory confirm intent will be lost).
        compose.runOnUiThread {
            first.updates.onBackgrounded()
            first.updates.onInstallResult(
                Intent(UpdateInstallReceiver.ACTION_INSTALL_STATUS).apply {
                    putExtra(UpdateInstallReceiver.EXTRA_NONCE, firstNonce)
                    putExtra(
                        PackageInstaller.EXTRA_STATUS,
                        PackageInstaller.STATUS_PENDING_USER_ACTION,
                    )
                    putExtra(PackageInstaller.EXTRA_SESSION_ID, firstSessionId)
                    putExtra(
                        Intent.EXTRA_INTENT,
                        Intent("android.content.pm.action.CONFIRM_INSTALL"),
                    )
                }
            )
        }
        assertTrue(first.updates.state.value is UpdateState.NeedsConfirmation)

        // Simulate process death & recreation: must restore NeedsConfirmation (never Installing),
        // preserve the live session during startup cleanup, and let Continue abandon the old
        // session and commit a fresh session without waiting for a redelivered broadcast.
        val recreated =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        assertEquals(
            firstSessionId,
            (recreated.updates.state.value as? UpdateState.NeedsConfirmation)?.sessionId,
        )
        compose.runOnUiThread { recreated.updates.start() }
        settled { installer.keptSessionsOnCleanup.contains(firstSessionId) }

        compose.runOnUiThread { recreated.updates.downloadAndInstall() }
        settled {
            recreated.updates.state.value is UpdateState.Installing &&
                installer.installedSessionId != firstSessionId
        }
        assertTrue(
            "Continue must abandon the orphaned session",
            installer.abandonedSessions.contains(firstSessionId),
        )
        val secondNonce = installer.installedNonce!!
        assertEquals(2, installer.commitCount)

        // Test cold broadcast (no initialized AppModel): STATUS_SUCCESS clears persisted
        // pending state & cached APK WITHOUT instantiating AppModel.
        app.modelOverride = null
        val cachedApk =
            File(app.cacheDir, "${AppUpdateController.CACHE_SUBDIR}/river-pilot-android-6.apk")
        assertTrue(cachedApk.isFile)
        UpdateInstallReceiver()
            .onReceive(
                app,
                Intent(UpdateInstallReceiver.ACTION_INSTALL_STATUS).apply {
                    putExtra(UpdateInstallReceiver.EXTRA_NONCE, secondNonce)
                    putExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_SUCCESS)
                },
            )
        assertNull(
            "Cold receiver must not lazily instantiate AppModel",
            app.initializedModelOrNull(),
        )
        assertFalse("Cold STATUS_SUCCESS must delete cached APK", cachedApk.exists())
        val prefs = app.getSharedPreferences(AppUpdateController.PREFS_NAME, Context.MODE_PRIVATE)
        assertNull(prefs.getString("updatesPendingNonce", null))
    }

    @Test
    fun cancellingDuringApkStagingAbandonsSessionAndNeverLeavesInstalling() {
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = true)
        val enteredStaging = CountDownLatch(1)
        val allowFinish = CountDownLatch(1)
        installer.onBeforeCommit = {
            enteredStaging.countDown()
            allowFinish.await(5, TimeUnit.SECONDS)
        }
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { model.updates.checkNow() }
        settled { model.updates.state.value is UpdateState.Available }

        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { enteredStaging.count == 0L }

        // Cancel while staging is mid-copy, then release staging.
        compose.runOnUiThread { model.updates.cancelDownload() }
        assertTrue(model.updates.state.value is UpdateState.Available)
        allowFinish.countDown()

        settled { installer.abandonedSessions.isNotEmpty() }
        ShadowLooper.idleMainLooper()

        assertEquals("Cancelled staging must never commit session", 0, installer.commitCount)
        assertTrue(model.updates.state.value is UpdateState.Available)
        val prefs = app.getSharedPreferences(AppUpdateController.PREFS_NAME, Context.MODE_PRIVATE)
        assertNull(prefs.getString("updatesPendingNonce", null))
    }

    @Test
    fun rapidCancelThenUpdateSerializesPartCleanupAndKeepsSecondJobCancellable() {
        val payload = "signed-apk-bytes".toByteArray()
        val digest = sha256Hex(payload)
        val firstEntered = CompletableDeferred<Unit>()
        val firstCleanupGate = CompletableDeferred<Unit>()
        val firstCleanupDone = AtomicBoolean(false)
        val secondEntered = CompletableDeferred<Unit>()
        val secondGate = CompletableDeferred<Unit>()
        var secondSawFirstCleanupDone = false
        var calls = 0

        val racingClient =
            object : ApkDownloadClient {
                override suspend fun fetchLatestPointer(savedEtag: String?): PointerCheckResult =
                    PointerCheckResult.Latest(6, "\"etag-6\"")

                override suspend fun fetchSha256Sums(versionCode: Int): String = digest

                override suspend fun downloadVerifiedApk(
                    release: AvailableRelease,
                    cacheDir: File,
                    onProgress: (Long, Long?) -> Unit,
                ): File {
                    val attempt = ++calls
                    cacheDir.mkdirs()
                    val part = File(cacheDir, "river-pilot-android-${release.versionCode}.apk.part")
                    if (attempt == 1) {
                        part.writeText("first")
                        firstEntered.complete(Unit)
                        try {
                            CompletableDeferred<Unit>().await()
                        } finally {
                            // Simulate slow blocking .part cleanup after cancellation.
                            withContext(NonCancellable) {
                                firstCleanupGate.await()
                                part.delete()
                                firstCleanupDone.set(true)
                            }
                        }
                    } else {
                        secondSawFirstCleanupDone = firstCleanupDone.get()
                        part.writeBytes(payload)
                        secondEntered.complete(Unit)
                        try {
                            secondGate.await()
                        } catch (e: CancellationException) {
                            part.delete()
                            throw e
                        }
                        val target =
                            File(cacheDir, "river-pilot-android-${release.versionCode}.apk")
                        part.renameTo(target)
                        return target
                    }
                    error("unreachable")
                }

                override fun apkUrl(versionCode: Int): String =
                    "https://github.com/riverai-org/river-pilot/releases/download/river-pilot-android/$versionCode/river-pilot-android.apk"
            }

        val installer = FakeApkInstaller(canInstall = true)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { racingClient },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { model.updates.checkNow() }
        settled { model.updates.state.value is UpdateState.Available }

        // Start download A, then Cancel -> Start B -> Cancel -> Start C while A is STILL blocked
        // in .part cleanup. Download C must still wait for A's cleanup via downloadMutex.
        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { firstEntered.isCompleted }
        compose.runOnUiThread {
            model.updates.cancelDownload()
            model.updates.downloadAndInstall() // retry B (waiting on mutex held by A)
            model.updates.cancelDownload() // cancel B while waiting
            model.updates.downloadAndInstall() // retry C (must still wait on A!)
        }
        assertTrue(model.updates.state.value is UpdateState.Downloading)
        assertFalse("Download C must wait for download A cleanup", secondEntered.isCompleted)

        // Release download A cleanup; download C must start only after A finished deleting .part.
        firstCleanupGate.complete(Unit)
        settled { secondEntered.isCompleted }
        assertTrue("Download C must observe download A cleanup complete", secondSawFirstCleanupDone)

        // Download C must still be cancellable cleanly.
        compose.runOnUiThread { model.updates.cancelDownload() }
        assertTrue(model.updates.state.value is UpdateState.Available)
        secondGate.complete(Unit)
        ShadowLooper.idleMainLooper()
        assertEquals(0, installer.commitCount)
        assertTrue(model.updates.state.value is UpdateState.Available)
    }

    @Test
    fun cancelAfterSessionTransitionIsIgnoredAndNeverStrandsCommittedSession() {
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = true)
        val committed = CountDownLatch(1)
        val finishCommit = CountDownLatch(1)
        val racingInstaller =
            object : ApkInstaller by installer {
                override fun install(
                    apkFile: File,
                    sessionNonce: String,
                    checkActive: () -> Unit,
                    onSessionCreated: (sessionId: Int) -> Unit,
                ) {
                    val sid = installer.nextSessionId++
                    checkActive()
                    onSessionCreated(sid)
                    installer.installedFile = apkFile
                    installer.installedNonce = sessionNonce
                    installer.installedSessionId = sid
                    installer.sessionAlive = true
                    installer.commitCount += 1
                    committed.countDown()
                    finishCommit.await(5, TimeUnit.SECONDS)
                }
            }
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = racingInstaller,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { model.updates.checkNow() }
        settled { model.updates.state.value is UpdateState.Available }

        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { committed.count == 0L }

        // State is already Installing (locked with transitionLock); a late cancelDownload() must
        // be a no-op and leave the committed session and nonce intact.
        compose.runOnUiThread { model.updates.cancelDownload() }
        finishCommit.countDown()
        ShadowLooper.idleMainLooper()

        assertTrue(model.updates.state.value is UpdateState.Installing)
        assertTrue("Committed session must not be abandoned", installer.abandonedSessions.isEmpty())
        val prefs = app.getSharedPreferences(AppUpdateController.PREFS_NAME, Context.MODE_PRIVATE)
        assertEquals(installer.installedNonce, prefs.getString("updatesPendingNonce", null))
    }

    @Test
    fun startupCleanupSerializesWithDownloadMutexSoPartFileIsNeverDeleted() {
        val payload = "signed-apk-bytes".toByteArray()
        val digest = sha256Hex(payload)
        val cacheDir = File(app.cacheDir, AppUpdateController.CACHE_SUBDIR).apply { mkdirs() }
        val staleV4 = File(cacheDir, "river-pilot-android-4.apk").apply { writeText("old") }
        val prefs = app.getSharedPreferences(AppUpdateController.PREFS_NAME, Context.MODE_PRIVATE)
        prefs
            .edit()
            .putLong("updatesLastCheckedMillis", System.currentTimeMillis())
            .putInt("updatesLastKnownVersion", 6)
            .putString("updatesLastKnownSha256", digest)
            .commit()

        var partIntactBeforeRename = false
        val client =
            object : ApkDownloadClient {
                override suspend fun fetchLatestPointer(savedEtag: String?): PointerCheckResult =
                    PointerCheckResult.NotModified

                override suspend fun fetchSha256Sums(versionCode: Int): String = digest

                override suspend fun downloadVerifiedApk(
                    release: AvailableRelease,
                    cacheDir: File,
                    onProgress: (Long, Long?) -> Unit,
                ): File {
                    cacheDir.mkdirs()
                    val part = File(cacheDir, "river-pilot-android-${release.versionCode}.apk.part")
                    part.writeBytes(payload)
                    // Hold .part briefly so any unsynchronized startup cleanup would unlink it.
                    Thread.sleep(50)
                    partIntactBeforeRename = part.isFile
                    val target = File(cacheDir, "river-pilot-android-${release.versionCode}.apk")
                    part.renameTo(target)
                    return target
                }

                override fun apkUrl(versionCode: Int): String =
                    "https://github.com/riverai-org/river-pilot/releases/download/river-pilot-android/$versionCode/river-pilot-android.apk"
            }
        val installer = FakeApkInstaller(canInstall = true)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        assertTrue(model.updates.state.value is UpdateState.Available)

        // Start startup cleanup AND immediately start downloading the restored Available update.
        compose.runOnUiThread {
            model.updates.start()
            model.updates.downloadAndInstall()
        }
        settled { model.updates.state.value is UpdateState.Installing && !staleV4.exists() }

        assertTrue("Startup cleanup must never delete an active .part file", partIntactBeforeRename)
        assertFalse("Stale cached v4 APK must still be cleaned up", staleV4.exists())
        assertEquals(1, installer.commitCount)
        assertTrue(
            "Startup cleanup must preserve a newly committed session",
            installer.abandonedSessions.isEmpty(),
        )
        assertTrue(installer.isSessionAlive(installer.installedSessionId))
    }

    @Test
    fun checksumFetchFailureUsesFailureBackoffInsteadOfFourHourThrottle() {
        val clock = AtomicLong(10_000_000L)
        var failChecksum = true
        val payload = "signed-apk-bytes".toByteArray()
        val digest = sha256Hex(payload)
        var pointerCalls = 0
        var shaCalls = 0
        val client =
            object : ApkDownloadClient {
                override suspend fun fetchLatestPointer(savedEtag: String?): PointerCheckResult {
                    pointerCalls += 1
                    return PointerCheckResult.Latest(6, "\"etag-6\"")
                }

                override suspend fun fetchSha256Sums(versionCode: Int): String {
                    shaCalls += 1
                    if (failChecksum) {
                        throw ai.river.pilot.kit.UpdateProblem("Temporary checksum error")
                    }
                    return digest
                }

                override suspend fun downloadVerifiedApk(
                    release: AvailableRelease,
                    cacheDir: File,
                    onProgress: (Long, Long?) -> Unit,
                ): File = error("unused")

                override fun apkUrl(versionCode: Int): String =
                    "https://github.com/riverai-org/river-pilot/releases/download/river-pilot-android/$versionCode/river-pilot-android.apk"
            }
        val installer = FakeApkInstaller()
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                    updateNowMillis = clock::get,
                )
            )
        // First auto-check: pointer succeeds, SHA256SUMS fails -> stays Idle and must NOT record
        // lastCheckedMillis (hourly throttle); only 15m failure backoff applies.
        compose.runOnUiThread { model.updates.maybeAutoCheck() }
        settled { shaCalls == 1 && model.updates.state.value == UpdateState.Idle }
        val prefs = app.getSharedPreferences(AppUpdateController.PREFS_NAME, Context.MODE_PRIVATE)
        assertEquals(0L, prefs.getLong("updatesLastCheckedMillis", 0L))
        assertEquals(1, prefs.getInt("updatesConsecutiveFailures", 0))

        // Within 15m failure backoff, auto-check is skipped.
        clock.addAndGet(5 * 60_000L)
        compose.runOnUiThread { model.updates.maybeAutoCheck() }
        ShadowLooper.idleMainLooper()
        assertEquals(1, pointerCalls)

        // At 15m (before the hourly normal throttle), auto-check retries and discovers Available.
        failChecksum = false
        clock.addAndGet(10 * 60_000L)
        compose.runOnUiThread { model.updates.maybeAutoCheck() }
        settled { model.updates.state.value is UpdateState.Available }
        assertEquals(2, pointerCalls)
        assertEquals(2, shaCalls)
        assertEquals(0, prefs.getInt("updatesConsecutiveFailures", 0))
    }

    @Test
    fun backgroundConfirmationRecoversOnForegroundAndDeadSessionResetsToAvailable() {
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = true, sessionAlive = true)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { model.updates.checkNow() }
        settled { model.updates.state.value is UpdateState.Available }
        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { model.updates.state.value is UpdateState.Installing }
        val nonce = installer.installedNonce!!

        // User left the app while downloading; Android delivers STATUS_PENDING_USER_ACTION.
        compose.runOnUiThread {
            model.updates.onBackgrounded()
            model.updates.onInstallResult(
                Intent(UpdateInstallReceiver.ACTION_INSTALL_STATUS).apply {
                    putExtra(UpdateInstallReceiver.EXTRA_NONCE, nonce)
                    putExtra(
                        PackageInstaller.EXTRA_STATUS,
                        PackageInstaller.STATUS_PENDING_USER_ACTION,
                    )
                    putExtra(PackageInstaller.EXTRA_SESSION_ID, installer.installedSessionId)
                    putExtra(
                        Intent.EXTRA_INTENT,
                        Intent("android.content.pm.action.CONFIRM_INSTALL"),
                    )
                }
            )
        }
        // Must enter NeedsConfirmation without attempting a background activity launch.
        assertTrue(model.updates.state.value is UpdateState.NeedsConfirmation)
        assertEquals(0, installer.launchedConfirmations)

        // Returning to foreground launches the confirmation prompt.
        compose.runOnUiThread { model.updates.onForegrounded() }
        assertEquals(1, installer.launchedConfirmations)
        assertTrue(model.updates.state.value is UpdateState.NeedsConfirmation)

        // If the user pressed Home on the dialog and returns, foregrounding relaunches it.
        compose.runOnUiThread { model.updates.onForegrounded() }
        assertEquals(2, installer.launchedConfirmations)

        // If Android expired/abandoned the session, foregrounding recovers cleanly to Available.
        installer.sessionAlive = false
        compose.runOnUiThread { model.updates.onForegrounded() }
        assertTrue(model.updates.state.value is UpdateState.Available)
    }

    @Test
    fun tappingUpdateCancelsInFlightBackgroundCheckAndStartsDownloadingImmediately() {
        val clock = AtomicLong(10_000_000L)
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = true)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                    updateNowMillis = clock::get,
                )
            )
        compose.runOnUiThread { model.updates.start() }
        settled { model.updates.state.value is UpdateState.Available }

        // Start a stalled background refresh check while Available is showing.
        val gate = CompletableDeferred<Unit>()
        client.pointerGate = gate
        clock.addAndGet(UpdatePolicy.CHECK_INTERVAL_MILLIS)
        compose.runOnUiThread { model.updates.maybeAutoCheck() }
        settled { client.pointerCalls == 2 }
        assertTrue(model.updates.state.value is UpdateState.Available)

        // Tapping Update cancels the background check and installs without waiting for gate.
        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { model.updates.state.value is UpdateState.Installing }
        assertEquals(1, client.downloadCalls)
    }

    @Test
    fun permissionSettingsActivityNotFoundIsCaughtWithoutCrashing() {
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = false, throwOnPermissionSettings = true)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { model.updates.checkNow() }
        settled { model.updates.state.value is UpdateState.Available }

        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { model.updates.state.value is UpdateState.Failed }
        assertEquals(1, installer.openedPermissionSettings)
        assertTrue(
            (model.updates.state.value as UpdateState.Failed)
                .message
                .contains("settings", ignoreCase = true)
        )
    }

    @Test
    fun signatureMismatchDeletesDownloadedApkAndFailsClosed() {
        val client = FakeDownloadClient(latestVersion = 6)
        val installer =
            FakeApkInstaller(
                verification =
                    ApkVerificationResult.Invalid(
                        "Downloaded update signing certificate did not match this build."
                    )
            )
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { model.updates.checkNow() }
        settled { model.updates.state.value is UpdateState.Available }

        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { model.updates.state.value is UpdateState.Failed }

        val failed = model.updates.state.value as UpdateState.Failed
        assertTrue(failed.message.contains("signing certificate", ignoreCase = true))
        assertNull(installer.installedNonce)
        assertFalse(
            File(app.cacheDir, "${AppUpdateController.CACHE_SUBDIR}/river-pilot-android-6.apk")
                .exists()
        )
    }

    @Test
    fun missingInstallPermissionOpensSettingsAndAutoResumesOnForegroundAfterReverifying() {
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = false)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        compose.runOnUiThread { model.updates.checkNow() }
        settled { model.updates.state.value is UpdateState.Available }

        compose.runOnUiThread { model.updates.downloadAndInstall() }
        settled { model.updates.state.value is UpdateState.NeedsInstallPermission }
        assertEquals(1, installer.openedPermissionSettings)
        assertNull(installer.installedNonce)

        // Tamper with the cached APK while user was in Settings; resuming must re-download.
        val cached = File((model.updates.state.value as UpdateState.NeedsInstallPermission).apkPath)
        cached.writeText("tampered")
        installer.canInstall = true

        compose.runOnUiThread { model.updates.onForegrounded() }
        settled { model.updates.state.value is UpdateState.Installing }
        assertEquals(2, client.downloadCalls)
        assertEquals(sha256Hex(client.apkPayload), sha256Hex(installer.installedFile!!.readBytes()))
    }

    @Test
    fun androidApkInstallerCommitsSessionWithExplicitReceiverAndAbandonsOnError() {
        val realInstaller = AndroidApkInstaller(app)
        val apk =
            File(app.cacheDir, "test-commit.apk").apply { writeBytes("apk-data".toByteArray()) }
        var createdId = AndroidApkInstaller.NO_SESSION
        realInstaller.install(apk, sessionNonce = "nonce-123") { sid -> createdId = sid }
        assertTrue(createdId > 0)
        assertTrue(realInstaller.isSessionAlive(createdId))
        assertNotNull(app.packageManager.packageInstaller.getSessionInfo(createdId))

        // Cleanup keeps the active pending session ID.
        realInstaller.cleanupOrphanedSessions(keepSessionId = createdId)
        assertTrue(realInstaller.isSessionAlive(createdId))

        // Failure mid-install (missing APK) abandons the newly created session cleanly.
        val beforeSessions =
            app.packageManager.packageInstaller.mySessions.map { it.sessionId }.toSet()
        try {
            realInstaller.install(File(app.cacheDir, "missing.apk"), "nonce-bad") {}
            throw AssertionError("Expected missing file to fail install")
        } catch (_: Exception) {
            // expected
        }
        val afterSessions =
            app.packageManager.packageInstaller.mySessions.map { it.sessionId }.toSet()
        assertEquals("Failed install must abandon its session", beforeSessions, afterSessions)
        apk.delete()
    }

    @Test
    fun homeBannerAndSettingsControlsDriveUpdateFlowAndDismissal() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = true)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        model.chooseOrderingHost(macId)
        compose.runOnUiThread {
            model.store.start()
            model.updates.start()
        }
        compose.setContent { RiverPilotTheme { RootScreen(model) } }

        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.updates.state.value is UpdateState.Available
        }
        compose.waitForIdle()

        compose.onNodeWithTag("update-banner").assertIsDisplayed()
        compose.onNodeWithText("Update available").assertIsDisplayed()
        compose.onNodeWithText("Version 6 is ready to install.").assertIsDisplayed()

        compose.onNodeWithTag("update-banner-later").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("update-banner").assertDoesNotExist()

        compose.runOnUiThread { model.showSettings = true }
        compose.waitForIdle()
        compose.onNodeWithTag("settings-about").performScrollTo().performClick()
        compose.onNodeWithTag("updates-auto-check").performScrollTo().assertIsDisplayed()
        compose
            .onNodeWithTag("settings-install-update")
            .performScrollTo()
            .assertIsDisplayed()
            .performClick()

        settled { model.updates.state.value is UpdateState.Installing }
        assertNotNull(installer.installedNonce)
    }

    @Test
    fun devBuildsDisableAutoUpdatesWithoutCreatingClient() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        var created = 0
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = {
                        created += 1
                        FakeDownloadClient()
                    },
                )
            )
        compose.setContent { RiverPilotTheme { SettingsScreen(model, onDone = {}) } }
        compose.waitForIdle()
        compose.onNodeWithTag("settings-about").performScrollTo().performClick()

        assertEquals(UpdateState.Unsupported, model.updates.state.value)
        assertEquals("Dev builds must not eagerly instantiate update client", 0, created)
        compose.onNodeWithText("Off in dev builds").performScrollTo().assertIsDisplayed()
        compose.onNodeWithTag("updates-auto-check").assertDoesNotExist()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun rendersUpdateBannerAndSettingsInLightAndDark() {
        PairingPreferences(app).saveAll(listOf(macPairing))
        val client = FakeDownloadClient(latestVersion = 6)
        val installer = FakeApkInstaller(canInstall = true)
        val model =
            track(
                AppModel(
                    app,
                    relayClient = relayServingMac(),
                    updateClient = { client },
                    apkInstaller = installer,
                    updatesSupported = true,
                    currentVersionCode = 5,
                )
            )
        model.chooseOrderingHost(macId)
        compose.runOnUiThread {
            model.store.start()
            model.updates.start()
        }
        var dark by mutableStateOf(false)
        compose.setContent { RiverPilotTheme(dark = dark) { RootScreen(model) } }
        settled {
            model.store.host(macId)?.hasCurrentSnapshot == true &&
                model.updates.state.value is UpdateState.Available
        }
        compose.waitForIdle()

        val outDir = File("build/reports/updates").apply { mkdirs() }
        fun captureAndCheck(name: String): Bitmap {
            val bitmap = compose.onRoot().captureToImage().asAndroidBitmap()
            assertTrue("Expected non-empty render for $name", bitmap.width > 0 && bitmap.height > 0)
            File(outDir, name).outputStream().use {
                bitmap.compress(Bitmap.CompressFormat.PNG, 100, it)
            }
            return bitmap
        }

        val bannerLight = captureAndCheck("update-banner-light.png")
        compose.runOnIdle { dark = true }
        compose.waitForIdle()
        val bannerDark = captureAndCheck("update-banner-dark.png")
        assertFalse("Light and dark banner renders must differ", bannerLight.sameAs(bannerDark))

        compose.runOnIdle {
            dark = false
            model.showSettings = true
        }
        compose.waitForIdle()
        compose.onNodeWithTag("settings-about").performScrollTo().performClick()
        compose.onNodeWithTag("settings-install-update").performScrollTo()
        compose.waitForIdle()
        val settingsLight = captureAndCheck("settings-updates-light.png")
        compose.runOnIdle { dark = true }
        compose.waitForIdle()
        val settingsDark = captureAndCheck("settings-updates-dark.png")
        assertFalse(
            "Light and dark Settings renders must differ",
            settingsLight.sameAs(settingsDark),
        )
    }
}
