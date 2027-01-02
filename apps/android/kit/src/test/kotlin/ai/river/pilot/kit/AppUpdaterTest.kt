package ai.river.pilot.kit

import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.nio.file.Files
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class AppUpdaterTest {
    private fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") { "%02x".format(it) }

    @Test
    fun pointerParserAcceptsValidMarkerAndRejectsMalformedOrZero() {
        val body =
            "<!-- river-pilot-android version code: 42 -->\nThe current River Pilot Android release is **42**.\n"
        assertEquals(42, ReleaseMetadataParser.parsePointerVersionCode(body))
        assertEquals(
            7,
            ReleaseMetadataParser.parsePointerVersionCode(
                "<!-- river-pilot-android version code: 7 -->\r\n"
            ),
        )

        for (bad in
            listOf(
                "",
                "<!-- river-pilot-android version code: 0 -->",
                "<!-- river-pilot-android version code: 05 -->",
                "<!-- river-pilot-android version code: -3 -->",
                "The current release is 5\n<!-- river-pilot-android version code: 5 -->",
                "<!-- river-pilot-android version code: 99999999999 -->",
            )) {
            try {
                ReleaseMetadataParser.parsePointerVersionCode(bad)
                fail("Expected malformed pointer to be rejected: $bad")
            } catch (_: UpdateProblem) {
                // expected
            }
        }
    }

    @Test
    fun sha256SumsParserRequiresSingleExactAssetLine() {
        val hash = "a".repeat(64)
        assertEquals(
            hash,
            ReleaseMetadataParser.parseSha256Sums("$hash  river-pilot-android.apk\n"),
        )
        assertEquals(
            hash,
            ReleaseMetadataParser.parseSha256Sums("$hash  river-pilot-android.apk\r\n"),
        )

        for (bad in
            listOf(
                "",
                "${"A".repeat(64)}  river-pilot-android.apk",
                "$hash  other.apk",
                "$hash river-pilot-android.apk",
                "$hash  river-pilot-android.apk\n$hash  river-pilot-android.apk",
                "deadbeef  river-pilot-android.apk",
            )) {
            try {
                ReleaseMetadataParser.parseSha256Sums(bad)
                fail("Expected malformed SHA256SUMS to be rejected: $bad")
            } catch (_: UpdateProblem) {
                // expected
            }
        }
    }

    @Test
    fun urlAllowlistMatchesStrictGitHubReleaseHostsAndRejectsUserContentAndDowngrades() {
        val prod = UpdateTransportConfig()
        assertTrue(
            ReleaseMetadataParser.isAllowedUrl(
                "https://api.github.com/repos/riverai-org/river-pilot",
                prod,
            )
        )
        assertTrue(
            ReleaseMetadataParser.isAllowedUrl(
                "https://github.com/riverai-org/river-pilot/releases",
                prod,
            )
        )
        assertTrue(
            ReleaseMetadataParser.isAllowedUrl(
                "https://release-assets.githubusercontent.com/asset",
                prod,
            )
        )
        assertTrue(
            ReleaseMetadataParser.isAllowedUrl("https://objects.githubusercontent.com/asset", prod)
        )
        assertTrue(
            ReleaseMetadataParser.isAllowedUrl(
                "https://github-releases.githubusercontent.com/asset",
                prod,
            )
        )

        for (bad in
            listOf(
                "http://github.com/riverai-org/river-pilot",
                "https://github.com:8443/riverai-org/river-pilot",
                "https://user@github.com/riverai-org/river-pilot",
                "https://github.com.evil.example/asset",
                "https://evilgithubusercontent.com/asset",
                "https://raw.githubusercontent.com/attacker/repo/main/a.apk",
                "https://gist.githubusercontent.com/attacker/1/raw/a.apk",
                "https://user-images.githubusercontent.com/1/a.apk",
                "https://example.com/river-pilot-android.apk",
                "not a url",
            )) {
            assertFalse(
                "Expected URL to be rejected: $bad",
                ReleaseMetadataParser.isAllowedUrl(bad, prod),
            )
        }
        for (badHost in
            listOf(
                ".githubusercontent.com",
                "a..b.githubusercontent.com",
                "raw.githubusercontent.com",
                "gist.githubusercontent.com",
                "githubusercontent.com",
            )) {
            assertFalse(
                "Expected host to be rejected: $badHost",
                ReleaseMetadataParser.isGithubReleaseHost(badHost),
            )
        }
    }

    @Test
    fun updatePolicyEnforcesThrottleBackoffRetryAfterAndBackwardClockRecovery() {
        assertEquals(15 * 60_000L, UpdatePolicy.failureBackoffMillis(1))
        assertEquals(30 * 60_000L, UpdatePolicy.failureBackoffMillis(2))
        assertEquals(60 * 60_000L, UpdatePolicy.failureBackoffMillis(3))
        assertEquals(120 * 60_000L, UpdatePolicy.failureBackoffMillis(4))
        assertEquals(240 * 60_000L, UpdatePolicy.failureBackoffMillis(5))
        assertEquals(240 * 60_000L, UpdatePolicy.failureBackoffMillis(12))

        val t0 = 1_000_000_000L
        assertEquals(0L, UpdatePolicy.autoCheckDelayMillis(t0, 0L, 0L, 0))
        assertEquals(59 * 60_000L, UpdatePolicy.autoCheckDelayMillis(t0 + 60_000L, t0, 0L, 0))
        assertEquals(0L, UpdatePolicy.autoCheckDelayMillis(t0 + 60 * 60_000L, t0, 0L, 0))
        // Backward clock jump must not stall checks forever.
        assertEquals(0L, UpdatePolicy.autoCheckDelayMillis(t0 - 10_000L, t0, t0, 1))
        assertEquals(
            0L,
            UpdatePolicy.autoCheckDelayMillis(
                t0 - UpdatePolicy.MAX_FAILURE_BACKOFF_MILLIS,
                t0,
                t0,
                1,
                retryAfterUntilMillis = t0 + 120_000L,
            ),
        )
        // The latest deadline wins when successful checks, backoff and Retry-After overlap.
        assertEquals(
            90_000L,
            UpdatePolicy.autoCheckDelayMillis(
                t0 + 30_000L,
                0L,
                0L,
                0,
                retryAfterUntilMillis = t0 + 120_000L,
            ),
        )
        assertEquals(
            0L,
            UpdatePolicy.autoCheckDelayMillis(
                t0 + 120_000L,
                0L,
                0L,
                0,
                retryAfterUntilMillis = t0 + 120_000L,
            ),
        )
        assertEquals(
            59 * 60_000L,
            UpdatePolicy.autoCheckDelayMillis(t0 + 60_000L, t0, t0, 1, t0 + 120_000L),
        )
        assertEquals(
            119 * 60_000L,
            UpdatePolicy.autoCheckDelayMillis(t0 + 60_000L, t0, t0, 4, t0 + 120_000L),
        )
        assertEquals(
            179 * 60_000L,
            UpdatePolicy.autoCheckDelayMillis(t0 + 60_000L, t0, t0, 4, t0 + 180 * 60_000L),
        )
    }

    @Test
    fun okHttpClientFetchesPointerWithEtagHandles304AndStripsApiHeadersOnRedirect() = runBlocking {
        val server = MockWebServer()
        val seenHeaders = mutableListOf<Pair<String, String?>>()
        server.dispatcher =
            object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.path.orEmpty()
                    seenHeaders += path to request.getHeader("X-GitHub-Api-Version")
                    return when (path) {
                        "/repos/riverai-org/river-pilot/releases/tags/river-pilot-android/latest" -> {
                            if (request.getHeader("If-None-Match") == "\"etag-v9\"") {
                                MockResponse().setResponseCode(304)
                            } else {
                                MockResponse()
                                    .setResponseCode(200)
                                    .addHeader("ETag", "\"etag-v9\"")
                                    .setBody(
                                        """{"tag_name":"river-pilot-android/latest","draft":false,"body":"<!-- river-pilot-android version code: 9 -->\nLatest."}"""
                                    )
                            }
                        }
                        "/riverai-org/river-pilot/releases/download/river-pilot-android/9/SHA256SUMS" ->
                            MockResponse()
                                .setResponseCode(302)
                                .addHeader("Location", "/cdn/SHA256SUMS")
                        "/cdn/SHA256SUMS" ->
                            MockResponse()
                                .setResponseCode(200)
                                .setBody("${"b".repeat(64)}  river-pilot-android.apk\n")
                        else -> MockResponse().setResponseCode(404)
                    }
                }
            }
        server.start()
        try {
            val origin = server.url("").toString().trimEnd('/')
            val config =
                UpdateTransportConfig(
                    apiOrigin = origin,
                    githubOrigin = origin,
                    httpsOnly = false,
                    extraAllowedHosts = setOf(server.hostName),
                )
            val client = OkHttpApkDownloadClient(config = config, userAgent = "test-agent")

            val first = client.fetchLatestPointer(savedEtag = null)
            assertEquals(PointerCheckResult.Latest(9, "\"etag-v9\""), first)

            val second = client.fetchLatestPointer(savedEtag = "\"etag-v9\"")
            assertEquals(PointerCheckResult.NotModified, second)

            val sum = client.fetchSha256Sums(9)
            assertEquals("b".repeat(64), sum)
            assertEquals(null, seenHeaders.last { it.first == "/cdn/SHA256SUMS" }.second)
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun okHttpClientRejectsUntrustedRedirectAndCapturesRateLimitRetryAfter() = runBlocking {
        val server = MockWebServer()
        server.dispatcher =
            object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse =
                    when (request.path) {
                        "/repos/riverai-org/river-pilot/releases/tags/river-pilot-android/latest" ->
                            MockResponse()
                                .setResponseCode(403)
                                .addHeader("Retry-After", "600")
                                .setBody("""{"message":"Secondary rate limit"}""")
                        "/riverai-org/river-pilot/releases/download/river-pilot-android/9/SHA256SUMS" ->
                            MockResponse()
                                .setResponseCode(302)
                                .addHeader(
                                    "Location",
                                    "https://raw.githubusercontent.com/evil/SHA256SUMS",
                                )
                        else -> MockResponse().setResponseCode(404)
                    }
            }
        server.start()
        try {
            val origin = server.url("").toString().trimEnd('/')
            val config =
                UpdateTransportConfig(
                    apiOrigin = origin,
                    githubOrigin = origin,
                    httpsOnly = false,
                    extraAllowedHosts = setOf(server.hostName),
                )
            val client = OkHttpApkDownloadClient(config = config)

            try {
                client.fetchLatestPointer(null)
                fail("Expected rate-limit UpdateProblem")
            } catch (e: UpdateProblem) {
                assertNotNull(e.retryAfterMillis)
                assertEquals(600_000L, e.retryAfterMillis)
            }

            try {
                client.fetchSha256Sums(9)
                fail("Expected untrusted redirect to be refused")
            } catch (e: UpdateProblem) {
                assertTrue(e.message.orEmpty().contains("untrusted", ignoreCase = true))
            }
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun downloadVerifiedApkStreamsVerifiesSha256ReusesValidCacheAndRejectsCorruptOrOversized() =
        runBlocking {
            val apkBytes = ByteArray(64 * 1024) { (it % 251).toByte() }
            val goodSha = sha256Hex(apkBytes)
            var downloads = 0

            val server = MockWebServer()
            server.dispatcher =
                object : Dispatcher() {
                    override fun dispatch(request: RecordedRequest): MockResponse =
                        when (request.path) {
                            "/riverai-org/river-pilot/releases/download/river-pilot-android/10/river-pilot-android.apk" ->
                                MockResponse()
                                    .setResponseCode(302)
                                    .addHeader("Location", "/cdn/good.apk")
                            "/cdn/good.apk" -> {
                                downloads += 1
                                MockResponse()
                                    .setResponseCode(200)
                                    .setBody(okio.Buffer().write(apkBytes))
                            }
                            "/riverai-org/river-pilot/releases/download/river-pilot-android/11/river-pilot-android.apk" ->
                                MockResponse()
                                    .setResponseCode(200)
                                    .setBody(okio.Buffer().write(ByteArray(1024) { 9 }))
                            "/riverai-org/river-pilot/releases/download/river-pilot-android/12/river-pilot-android.apk" ->
                                MockResponse()
                                    .setResponseCode(200)
                                    .setBody(okio.Buffer().write(ByteArray(2048) { 3 }))
                            else -> MockResponse().setResponseCode(404)
                        }
                }
            server.start()
            val cacheDir = Files.createTempDirectory("rp-update-test").toFile()
            try {
                val stale = File(cacheDir, "river-pilot-android-2.apk").apply { writeText("old") }
                val origin = server.url("").toString().trimEnd('/')
                val config =
                    UpdateTransportConfig(
                        apiOrigin = origin,
                        githubOrigin = origin,
                        httpsOnly = false,
                        extraAllowedHosts = setOf(server.hostName),
                        maxApkBytes = 128 * 1024L,
                    )
                val client = OkHttpApkDownloadClient(config = config)
                val release10 = AvailableRelease(10, goodSha, client.apkUrl(10))

                var lastBytes = 0L
                val downloaded =
                    client.downloadVerifiedApk(release10, cacheDir) { got, _ -> lastBytes = got }
                assertTrue(downloaded.isFile)
                assertEquals(apkBytes.size.toLong(), lastBytes)
                assertEquals(1, downloads)
                assertFalse("Stale cached APK must be deleted", stale.exists())

                // Second call reuses verified cache with zero network requests.
                val reused = client.downloadVerifiedApk(release10, cacheDir) { _, _ -> }
                assertEquals(downloaded, reused)
                assertEquals(1, downloads)

                // Checksum mismatch deletes .part and fails closed.
                val release11 = AvailableRelease(11, goodSha, client.apkUrl(11))
                try {
                    client.downloadVerifiedApk(release11, cacheDir) { _, _ -> }
                    fail("Expected checksum mismatch failure")
                } catch (e: UpdateProblem) {
                    assertTrue(e.message.orEmpty().contains("checksum", ignoreCase = true))
                }
                assertFalse(File(cacheDir, "river-pilot-android-11.apk.part").exists())
                assertFalse(File(cacheDir, "river-pilot-android-11.apk").exists())

                // Oversized download exceeds configured cap and cleans up .part.
                val smallCapClient =
                    OkHttpApkDownloadClient(config = config.copy(maxApkBytes = 512L))
                val release12 = AvailableRelease(12, goodSha, smallCapClient.apkUrl(12))
                try {
                    smallCapClient.downloadVerifiedApk(release12, cacheDir) { _, _ -> }
                    fail("Expected oversized download failure")
                } catch (e: UpdateProblem) {
                    assertTrue(e.message.orEmpty().contains("size", ignoreCase = true))
                }
                assertFalse(File(cacheDir, "river-pilot-android-12.apk.part").exists())
            } finally {
                cacheDir.deleteRecursively()
                server.shutdown()
            }
        }

    @Test
    fun cancellingStalledDownloadInterruptsPromptlyAndDeletesPartFile() = runBlocking {
        // Loopback TCP server that sends HTTP 200 headers and 64 bytes of a 64 KiB body, then
        // stalls indefinitely until the test tears down (testing full-lifetime Call.cancel()).
        val releaseServer = CountDownLatch(1)
        val headersSent = CountDownLatch(1)
        val listener = ServerSocket(0, 1, InetAddress.getLoopbackAddress())
        val serverThread =
            thread(isDaemon = true) {
                runCatching {
                    listener.accept().use { socket ->
                        val input = socket.getInputStream().bufferedReader()
                        while (true) {
                            val line = input.readLine() ?: break
                            if (line.isEmpty()) break
                        }
                        val out = socket.getOutputStream()
                        out.write(
                            ("HTTP/1.1 200 OK\r\n" +
                                    "Content-Length: 65536\r\n" +
                                    "Connection: close\r\n\r\n")
                                .toByteArray()
                        )
                        out.write(ByteArray(64) { 1 })
                        out.flush()
                        headersSent.countDown()
                        releaseServer.await(10, TimeUnit.SECONDS)
                    }
                }
            }
        val cacheDir = Files.createTempDirectory("rp-update-cancel").toFile()
        try {
            val origin = "http://127.0.0.1:${listener.localPort}"
            val config =
                UpdateTransportConfig(
                    apiOrigin = origin,
                    githubOrigin = origin,
                    httpsOnly = false,
                    extraAllowedHosts = setOf("127.0.0.1"),
                )
            val client = OkHttpApkDownloadClient(config = config)
            val release = AvailableRelease(15, "c".repeat(64), client.apkUrl(15))

            var cancelled = false
            val startedNanos = System.nanoTime()
            val downloadJob =
                launch(Dispatchers.IO) {
                    try {
                        client.downloadVerifiedApk(release, cacheDir) { _, _ -> }
                    } catch (_: CancellationException) {
                        cancelled = true
                        throw CancellationException("cancelled")
                    }
                }
            assertTrue(
                "Server should have sent response headers",
                headersSent.await(5, TimeUnit.SECONDS),
            )
            delay(100)
            downloadJob.cancel()
            downloadJob.join()
            val elapsedMs = (System.nanoTime() - startedNanos) / 1_000_000L

            assertTrue("Download job should have observed CancellationException", cancelled)
            assertTrue(
                "Cancellation must interrupt stalled read promptly (took ${elapsedMs}ms)",
                elapsedMs < 5_000L,
            )
            assertFalse(File(cacheDir, "river-pilot-android-15.apk.part").exists())
        } finally {
            releaseServer.countDown()
            runCatching { listener.close() }
            serverThread.join(2_000)
            cacheDir.deleteRecursively()
        }
    }
}
