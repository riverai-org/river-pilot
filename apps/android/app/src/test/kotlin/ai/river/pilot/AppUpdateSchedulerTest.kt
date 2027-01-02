package ai.river.pilot

import ai.river.pilot.kit.ApkDownloadClient
import ai.river.pilot.kit.AvailableRelease
import ai.river.pilot.kit.PointerCheckResult
import ai.river.pilot.kit.UpdatePolicy
import ai.river.pilot.kit.UpdateProblem
import ai.river.pilot.kit.UpdateState
import android.app.Application
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageInstaller
import androidx.core.content.edit
import java.io.File
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@OptIn(ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class AppUpdateSchedulerTest {
    @get:Rule val temporary = TemporaryFolder()
    private val hour = UpdatePolicy.CHECK_INTERVAL_MILLIS
    private val epoch = 1_000_000_000L

    private class Client : ApkDownloadClient {
        var version = 5
        var failure: UpdateProblem? = null
        var gate: CompletableDeferred<Unit>? = null
        var calls = 0
        var sums = 0
        val etags = mutableListOf<String?>()

        override suspend fun fetchLatestPointer(savedEtag: String?): PointerCheckResult {
            calls += 1
            etags += savedEtag
            gate?.await()
            failure?.let { throw it }
            val etag = "\"version-$version\""
            return if (etag == savedEtag) PointerCheckResult.NotModified
            else PointerCheckResult.Latest(version, etag)
        }

        override suspend fun fetchSha256Sums(versionCode: Int): String {
            sums += 1
            return "a".repeat(64)
        }

        override suspend fun downloadVerifiedApk(
            release: AvailableRelease,
            cacheDir: File,
            onProgress: (Long, Long?) -> Unit,
        ): File = error("Discovery must not download an APK")

        override fun apkUrl(versionCode: Int) = "https://fixture.invalid/$versionCode.apk"
    }

    private class Installer : ApkInstaller {
        override fun verifyApk(apkFile: File, expectedVersionCode: Int): ApkVerificationResult =
            error("Discovery must not verify or install an APK")

        override fun canRequestPackageInstalls() = false

        override fun openInstallPermissionSettings() = error("Unexpected permission prompt")

        override fun install(
            apkFile: File,
            sessionNonce: String,
            checkActive: () -> Unit,
            onSessionCreated: (Int) -> Unit,
        ) = error("Discovery must not install an APK")

        override fun isSessionAlive(sessionId: Int) = true

        override fun abandonSession(sessionId: Int) = error("Unexpected abandoned session")

        override fun launchConfirmation(confirmIntent: Intent) = error("Unexpected confirmation")

        override fun cleanupOrphanedSessions(keepSessionId: Int?) = Unit
    }

    private fun preferences(): SharedPreferences =
        RuntimeEnvironment.getApplication()
            .getSharedPreferences(temporary.newFolder().name, Context.MODE_PRIVATE)

    private fun TestScope.controller(
        client: Client,
        preferences: SharedPreferences = preferences(),
        supported: Boolean = true,
        factory: () -> ApkDownloadClient = { client },
    ) =
        AppUpdateController(
            preferences,
            temporary.newFolder(),
            backgroundScope,
            factory,
            Installer(),
            currentVersionCode = 5,
            updatesSupported = supported,
            nowMillis = { epoch + testScheduler.currentTime },
        )

    @Test
    fun foregroundChecksAtNextDueTimeWithOneSchedulerAndCachedEtags() = runTest {
        val client = Client()
        val updates = controller(client)
        updates.onForegrounded()
        runCurrent()
        assertEquals(1, client.calls)
        repeat(3) { updates.onForegrounded() }
        advanceTimeBy(hour - 1)
        runCurrent()
        assertEquals(1, client.calls)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(2, client.calls)
        assertEquals(listOf(null, "\"version-5\""), client.etags)
        client.version = 6
        advanceTimeBy(hour)
        runCurrent()
        assertEquals(3, client.calls)
        assertEquals(1, client.sums)
        assertTrue(updates.state.value is UpdateState.Available)
        updates.dismissBanner()
        advanceTimeBy(hour)
        runCurrent()
        assertEquals(4, client.calls)
        assertEquals(1, client.sums)
        assertFalse(updates.shouldShowBanner())
    }

    @Test
    fun backgroundCancelsTimerAndResumeUsesRemainingDeadline() = runTest {
        val client = Client()
        val updates = controller(client)
        updates.onForegrounded()
        runCurrent()
        advanceTimeBy(hour / 4)
        updates.onBackgrounded()
        advanceTimeBy(hour / 4)
        updates.maybeAutoCheck()
        runCurrent()
        assertEquals(1, client.calls)
        updates.onForegrounded()
        advanceTimeBy(hour / 2 - 1)
        runCurrent()
        assertEquals(1, client.calls)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(2, client.calls)
        updates.onBackgrounded()
        advanceTimeBy(2 * hour)
        runCurrent()
        assertEquals(2, client.calls)
        updates.onForegrounded()
        runCurrent()
        assertEquals(3, client.calls)
    }

    @Test
    fun autoOffAndCloseStopFutureDiscoveryWhileManualChecksRemainAvailable() = runTest {
        val client = Client()
        val updates = controller(client)
        updates.onForegrounded()
        runCurrent()
        updates.setAutoCheck(false)
        advanceTimeBy(2 * hour)
        updates.onForegrounded()
        runCurrent()
        assertEquals(1, client.calls)
        updates.checkNow()
        runCurrent()
        assertEquals(2, client.calls)
        updates.setAutoCheck(true)
        advanceTimeBy(hour - 1)
        runCurrent()
        assertEquals(2, client.calls)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(3, client.calls)
        updates.close()
        advanceTimeBy(2 * hour)
        runCurrent()
        assertEquals(3, client.calls)
    }

    @Test
    fun failedChecksRescheduleWithBackoffAndRetryAfterWithoutLifecycleEvents() = runTest {
        val client = Client().apply { failure = UpdateProblem("Unavailable") }
        val updates = controller(client)
        updates.onForegrounded()
        runCurrent()
        assertEquals(1, client.calls)
        assertEquals(UpdateState.Idle, updates.state.value)
        advanceTimeBy(UpdatePolicy.INITIAL_FAILURE_BACKOFF_MILLIS - 1)
        runCurrent()
        assertEquals(1, client.calls)
        client.failure = UpdateProblem("Rate limited", retryAfterMillis = 45 * 60_000L)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(2, client.calls)
        advanceTimeBy(45 * 60_000L - 1)
        runCurrent()
        assertEquals(2, client.calls)
        client.failure = null
        advanceTimeBy(1)
        runCurrent()
        assertEquals(3, client.calls)
        assertEquals(UpdateState.UpToDate, updates.state.value)
        advanceTimeBy(hour)
        runCurrent()
        assertEquals(4, client.calls)
    }

    @Test
    fun manualCheckBypassesBackoffAndMovesTheNextAutomaticDeadline() = runTest {
        val client = Client().apply { failure = UpdateProblem("Rate limited", 4 * hour) }
        val updates = controller(client)
        updates.onForegrounded()
        runCurrent()
        advanceTimeBy(60_000L)
        client.failure = null
        updates.checkNow()
        runCurrent()
        assertEquals(2, client.calls)
        advanceTimeBy(hour - 1)
        runCurrent()
        assertEquals(2, client.calls)
        advanceTimeBy(1)
        runCurrent()
        assertEquals(3, client.calls)
    }

    @Test
    fun foregroundChangesDoNotDuplicateAnInflightCheck() = runTest {
        val client = Client().apply { gate = CompletableDeferred() }
        val updates = controller(client)
        updates.onForegrounded()
        runCurrent()
        updates.onBackgrounded()
        updates.onForegrounded()
        updates.checkNow()
        advanceTimeBy(60_000L)
        runCurrent()
        assertEquals(1, client.calls)
        client.gate!!.complete(Unit)
        runCurrent()
        advanceTimeBy(hour - 60_000L)
        runCurrent()
        assertEquals(2, client.calls)
    }

    @Test
    fun pendingInstallPausesDiscoveryAndCancellationResumesItWithoutAnotherForeground() = runTest {
        val client = Client()
        val preferences = preferences()
        preferences.edit {
            putString("updatesPendingNonce", "fixture-nonce")
            putInt("updatesPendingVersion", 6)
            putString("updatesPendingSha256", "a".repeat(64))
            putInt("updatesPendingSessionId", 42)
        }
        val updates = controller(client, preferences)
        updates.onBackgrounded()
        updates.onForegrounded()
        advanceTimeBy(2 * hour)
        runCurrent()
        assertEquals(0, client.calls)
        assertTrue(updates.state.value is UpdateState.NeedsConfirmation)
        updates.onInstallResult(
            Intent()
                .putExtra(UpdateInstallReceiver.EXTRA_NONCE, "fixture-nonce")
                .putExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE_ABORTED)
        )
        runCurrent()
        assertEquals(1, client.calls)
    }

    @Test
    fun unsupportedBuildsNeverCreateAClientOrScheduleChecks() = runTest {
        val client = Client()
        val updates = controller(client, supported = false) { error("Unsupported client created") }
        updates.start()
        updates.onForegrounded()
        updates.setAutoCheck(true)
        updates.checkNow()
        advanceTimeBy(3 * hour)
        runCurrent()
        assertEquals(0, client.calls)
        assertEquals(UpdateState.Unsupported, updates.state.value)
    }
}
