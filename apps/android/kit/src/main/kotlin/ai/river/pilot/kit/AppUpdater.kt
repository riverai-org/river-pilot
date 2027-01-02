package ai.river.pilot.kit

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.security.MessageDigest
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response

/** A published Android APK release discovered from GitHub Releases. */
data class AvailableRelease(val versionCode: Int, val sha256: String, val apkUrl: String)

/** Lifecycle of an in-app Android update check, download, verification, and install. */
sealed interface UpdateState {
    /** Local checkout / debug builds use a different signer and do not take release updates. */
    data object Unsupported : UpdateState

    data object Idle : UpdateState

    data object Checking : UpdateState

    data object UpToDate : UpdateState

    data class Available(val release: AvailableRelease) : UpdateState

    data class Downloading(
        val release: AvailableRelease,
        val downloadedBytes: Long,
        val totalBytes: Long?,
    ) : UpdateState

    data class NeedsInstallPermission(val release: AvailableRelease, val apkPath: String) :
        UpdateState

    /**
     * Android's `PackageInstaller` requested user confirmation (`STATUS_PENDING_USER_ACTION`).
     * Keeping this state explicit with [sessionId] prevents the app from getting stuck if Android
     * 10+ blocks a background activity launch or the user presses Home on the confirmation prompt.
     */
    data class NeedsConfirmation(val release: AvailableRelease, val sessionId: Int) : UpdateState

    data class Installing(val release: AvailableRelease) : UpdateState

    data class Failed(val message: String, val release: AvailableRelease? = null) : UpdateState
}

/** A user-safe, expected failure during update discovery, download, or verification. */
class UpdateProblem(message: String, val retryAfterMillis: Long? = null, cause: Throwable? = null) :
    Exception(message, cause)

/**
 * Origins and transport policy for release discovery and download. Production always uses HTTPS
 * against GitHub's release hosts only; unit tests inject loopback MockWebServer origins.
 */
data class UpdateTransportConfig(
    val apiOrigin: String = "https://api.github.com",
    val githubOrigin: String = "https://github.com",
    val repository: String = "riverai-org/river-pilot",
    val httpsOnly: Boolean = true,
    val extraAllowedHosts: Set<String> = emptySet(),
    val maxMetadataBytes: Long = DEFAULT_MAX_METADATA_BYTES,
    val maxSha256SumsBytes: Long = DEFAULT_MAX_SHA256SUMS_BYTES,
    val maxApkBytes: Long = DEFAULT_MAX_APK_BYTES,
) {
    companion object {
        const val DEFAULT_MAX_METADATA_BYTES: Long = 1L * 1024 * 1024
        const val DEFAULT_MAX_SHA256SUMS_BYTES: Long = 4L * 1024
        const val DEFAULT_MAX_APK_BYTES: Long = 256L * 1024 * 1024
    }
}

/** Result of reading the `river-pilot-android/latest` pointer release. */
sealed interface PointerCheckResult {
    data object NotModified : PointerCheckResult

    data class Latest(val versionCode: Int, val etag: String?) : PointerCheckResult
}

/** Pure parsers and URL allowlist checks for `river-pilot-android` GitHub Releases. */
object ReleaseMetadataParser {
    const val APK_ASSET_NAME = "river-pilot-android.apk"
    const val POINTER_TAG = "river-pilot-android/latest"
    private val pointerLineRegex =
        Regex("""^<!-- river-pilot-android version code: ([1-9][0-9]{0,8}) -->$""")
    private val sha256LineRegex = Regex("""^([0-9a-f]{64})  river-pilot-android\.apk$""")
    private val allowedGithubHosts =
        setOf(
            "github.com",
            "api.github.com",
            "objects.githubusercontent.com",
            "release-assets.githubusercontent.com",
            "github-releases.githubusercontent.com",
        )

    /**
     * Parses the monotonic version code from the first line of `river-pilot-android/latest`'s
     * release body (written by `scripts/android-publish.sh`).
     */
    fun parsePointerVersionCode(body: String): Int {
        val firstLine = body.lineSequence().firstOrNull()?.trimEnd('\r').orEmpty()
        val match =
            pointerLineRegex.matchEntire(firstLine)
                ?: throw UpdateProblem("Release metadata did not carry a valid version code.")
        return match.groupValues[1].toIntOrNull()
            ?: throw UpdateProblem("Release metadata version code was out of range.")
    }

    /**
     * Parses `SHA256SUMS` published alongside `river-pilot-android.apk`. Requires exactly one
     * checksum line matching `river-pilot-android.apk`.
     */
    fun parseSha256Sums(text: String): String {
        val normalized = text.replace("\r\n", "\n").trimEnd('\n')
        val lines = normalized.split('\n')
        if (lines.size != 1) {
            throw UpdateProblem("Release checksum file had an unexpected format.")
        }
        val match =
            sha256LineRegex.matchEntire(lines[0])
                ?: throw UpdateProblem("Release checksum file did not match $APK_ASSET_NAME.")
        return match.groupValues[1]
    }

    /**
     * Strict allowlist of GitHub API and release-asset CDN hosts (excluding user-controlled hosts
     * like `raw.githubusercontent.com` or `gist.githubusercontent.com`).
     */
    fun isGithubReleaseHost(host: String): Boolean = host.lowercase() in allowedGithubHosts

    /**
     * Whether [url] satisfies the transport's HTTPS, no-userinfo, default-port, and host policy.
     */
    fun isAllowedUrl(url: String, config: UpdateTransportConfig): Boolean {
        val parsed = url.toHttpUrlOrNull() ?: return false
        return isAllowedHttpUrl(parsed, config)
    }

    internal fun isAllowedHttpUrl(url: HttpUrl, config: UpdateTransportConfig): Boolean {
        if (url.username.isNotEmpty() || url.password.isNotEmpty()) return false
        if (config.httpsOnly) {
            if (!url.isHttps || url.port != 443) return false
        } else {
            if (url.scheme != "https" && url.scheme != "http") return false
        }
        val host = url.host.lowercase()
        if (isGithubReleaseHost(host)) return true
        return config.extraAllowedHosts.any { it.equals(host, ignoreCase = true) }
    }

    /** Builds the deterministic direct download URL for a numbered Android release asset. */
    fun releaseAssetUrl(
        config: UpdateTransportConfig,
        versionCode: Int,
        assetName: String,
    ): String {
        require(versionCode > 0) { "versionCode must be positive" }
        val origin = config.githubOrigin.trimEnd('/')
        return "$origin/${config.repository}/releases/download/river-pilot-android/$versionCode/$assetName"
    }

    /** Constant-time SHA-256 check of a local file against a 64-char lowercase hex digest. */
    fun verifyFileSha256(file: File, expectedHex: String): Boolean {
        if (!file.isFile) return false
        val expected = hexToBytes(expectedHex) ?: return false
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
        file.inputStream().use { input ->
            while (true) {
                val read = input.read(buffer)
                if (read <= 0) break
                digest.update(buffer, 0, read)
            }
        }
        return MessageDigest.isEqual(digest.digest(), expected)
    }

    internal fun hexToBytes(hex: String): ByteArray? {
        if (hex.length != 64) return null
        val out = ByteArray(32)
        for (i in 0 until 32) {
            val hi = Character.digit(hex[i * 2], 16)
            val lo = Character.digit(hex[i * 2 + 1], 16)
            if (hi < 0 || lo < 0) return null
            out[i] = ((hi shl 4) or lo).toByte()
        }
        return out
    }
}

/** Cadence and failure backoff for automatic background update checks. */
object UpdatePolicy {
    const val CHECK_INTERVAL_MILLIS: Long = 60L * 60 * 1000
    const val INITIAL_FAILURE_BACKOFF_MILLIS: Long = 15L * 60 * 1000
    const val MAX_FAILURE_BACKOFF_MILLIS: Long = 4L * 60 * 60 * 1000

    fun failureBackoffMillis(consecutiveFailures: Int): Long {
        if (consecutiveFailures <= 0) return 0L
        val shift = (consecutiveFailures - 1).coerceAtMost(4)
        return (INITIAL_FAILURE_BACKOFF_MILLIS shl shift).coerceAtMost(MAX_FAILURE_BACKOFF_MILLIS)
    }

    /** Time until every success, failure and Retry-After window permits another check. */
    fun autoCheckDelayMillis(
        nowMillis: Long,
        lastCheckedMillis: Long,
        lastFailureMillis: Long,
        consecutiveFailures: Int,
        retryAfterUntilMillis: Long = 0L,
    ): Long {
        var remaining = 0L
        if (retryAfterUntilMillis > 0L && nowMillis < retryAfterUntilMillis) {
            // If the system clock jumped backwards by more than the max backoff, don't stall
            // forever.
            val retryDelay = retryAfterUntilMillis - nowMillis
            if (retryDelay <= MAX_FAILURE_BACKOFF_MILLIS) remaining = retryDelay
        }
        if (consecutiveFailures > 0 && lastFailureMillis > 0L) {
            val elapsed = nowMillis - lastFailureMillis
            val backoff = failureBackoffMillis(consecutiveFailures)
            if (elapsed in 0L until backoff) remaining = maxOf(remaining, backoff - elapsed)
        }
        if (lastCheckedMillis > 0L) {
            val elapsed = nowMillis - lastCheckedMillis
            if (elapsed in 0L until CHECK_INTERVAL_MILLIS) {
                remaining = maxOf(remaining, CHECK_INTERVAL_MILLIS - elapsed)
            }
        }
        return remaining
    }
}

/** Network operations for discovering and downloading verified Android APK releases. */
interface ApkDownloadClient {
    suspend fun fetchLatestPointer(savedEtag: String?): PointerCheckResult

    suspend fun fetchSha256Sums(versionCode: Int): String

    suspend fun downloadVerifiedApk(
        release: AvailableRelease,
        cacheDir: File,
        onProgress: (downloadedBytes: Long, totalBytes: Long?) -> Unit,
    ): File

    fun apkUrl(versionCode: Int): String
}

@Serializable
private data class GitHubReleasePayload(
    @SerialName("tag_name") val tagName: String = "",
    val draft: Boolean = false,
    val body: String = "",
)

/**
 * OkHttp-backed GitHub Releases client with strict HTTPS + host validation on every initial URL and
 * redirect hop, hard download size caps, full-lifetime coroutine cancellation via `Call.cancel()`,
 * and constant-time streaming SHA-256 verification.
 *
 * Public constructors intentionally avoid exposing OkHttp types in `:kit`'s public ABI.
 */
class OkHttpApkDownloadClient
internal constructor(
    private val config: UpdateTransportConfig,
    private val userAgent: String,
    baseClient: OkHttpClient?,
) : ApkDownloadClient {
    constructor(
        config: UpdateTransportConfig = UpdateTransportConfig(),
        userAgent: String = "river-pilot-android",
    ) : this(config, userAgent, baseClient = null)

    private val json = Json { ignoreUnknownKeys = true }

    private val client: OkHttpClient by lazy {
        (baseClient ?: OkHttpClient())
            .newBuilder()
            .followRedirects(false)
            .followSslRedirects(false)
            .connectTimeout(30, TimeUnit.SECONDS)
            .readTimeout(60, TimeUnit.SECONDS)
            .build()
    }

    override fun apkUrl(versionCode: Int): String =
        ReleaseMetadataParser.releaseAssetUrl(
            config,
            versionCode,
            ReleaseMetadataParser.APK_ASSET_NAME,
        )

    override suspend fun fetchLatestPointer(savedEtag: String?): PointerCheckResult =
        withContext(Dispatchers.IO) {
            val urlStr =
                "${config.apiOrigin.trimEnd('/')}/repos/${config.repository}/releases/tags/${ReleaseMetadataParser.POINTER_TAG}"
            val extraHeaders = buildMap {
                put("Accept", "application/vnd.github+json")
                put("X-GitHub-Api-Version", GITHUB_API_VERSION)
                if (!savedEtag.isNullOrBlank()) put("If-None-Match", savedEtag)
            }
            withValidatedResponse(urlStr, apiHeaders = extraHeaders) { response ->
                when (response.code) {
                    304 -> PointerCheckResult.NotModified
                    200 -> {
                        val text = readTextCapped(response, config.maxMetadataBytes)
                        val payload =
                            try {
                                json.decodeFromString<GitHubReleasePayload>(text)
                            } catch (e: Exception) {
                                throw UpdateProblem(
                                    "Could not read release information.",
                                    cause = e,
                                )
                            }
                        if (payload.tagName != ReleaseMetadataParser.POINTER_TAG || payload.draft) {
                            throw UpdateProblem(
                                "Release metadata did not match the expected release."
                            )
                        }
                        val versionCode =
                            ReleaseMetadataParser.parsePointerVersionCode(payload.body)
                        PointerCheckResult.Latest(versionCode, response.header("ETag"))
                    }
                    403,
                    429 -> {
                        val remaining = response.header("X-RateLimit-Remaining")
                        val retryAfter = parseRetryAfterMillis(response)
                        if (response.code == 429 || remaining == "0" || retryAfter != null) {
                            throw UpdateProblem(
                                "GitHub rate limit reached. Try again later.",
                                retryAfterMillis = retryAfter,
                            )
                        }
                        throw UpdateProblem("Could not check for updates (HTTP ${response.code}).")
                    }
                    else ->
                        throw UpdateProblem("Could not check for updates (HTTP ${response.code}).")
                }
            }
        }

    override suspend fun fetchSha256Sums(versionCode: Int): String =
        withContext(Dispatchers.IO) {
            val urlStr = ReleaseMetadataParser.releaseAssetUrl(config, versionCode, "SHA256SUMS")
            withValidatedResponse(urlStr, apiHeaders = emptyMap()) { response ->
                if (response.code != 200) {
                    throw UpdateProblem("Could not fetch update checksum (HTTP ${response.code}).")
                }
                val text = readTextCapped(response, config.maxSha256SumsBytes)
                ReleaseMetadataParser.parseSha256Sums(text)
            }
        }

    override suspend fun downloadVerifiedApk(
        release: AvailableRelease,
        cacheDir: File,
        onProgress: (downloadedBytes: Long, totalBytes: Long?) -> Unit,
    ): File =
        withContext(Dispatchers.IO) {
            val expectedBytes =
                ReleaseMetadataParser.hexToBytes(release.sha256)
                    ?: throw UpdateProblem("Release checksum was invalid.")
            if (!cacheDir.exists() && !cacheDir.mkdirs()) {
                throw UpdateProblem("Could not prepare update cache directory.")
            }
            val canonicalDir = cacheDir.canonicalFile
            val targetName = "river-pilot-android-${release.versionCode}.apk"
            val target = File(canonicalDir, targetName)
            val part = File(canonicalDir, "$targetName.part")
            require(
                target.canonicalFile.parentFile == canonicalDir &&
                    part.canonicalFile.parentFile == canonicalDir
            ) {
                "Update path escaped cache directory"
            }

            // Clean up any stale APK or partial downloads from other versions.
            canonicalDir.listFiles().orEmpty().forEach { child ->
                if (child.name != targetName) {
                    child.delete()
                }
            }

            // Reuse an already-downloaded APK only if its SHA-256 still matches.
            if (target.isFile && ReleaseMetadataParser.verifyFileSha256(target, release.sha256)) {
                val len = target.length()
                onProgress(len, len)
                return@withContext target
            }
            target.delete()

            val job = currentCoroutineContext().job
            try {
                withValidatedResponse(release.apkUrl, apiHeaders = emptyMap()) { response ->
                    if (response.code != 200) {
                        throw UpdateProblem("Could not download update (HTTP ${response.code}).")
                    }
                    val body = response.body ?: throw UpdateProblem("Update download was empty.")
                    val declaredLength = body.contentLength().takeIf { it > 0L }
                    if (declaredLength != null && declaredLength > config.maxApkBytes) {
                        throw UpdateProblem("Update package exceeded the maximum allowed size.")
                    }
                    val digest = MessageDigest.getInstance("SHA-256")
                    var total = 0L
                    var lastReport = 0L
                    val buffer = ByteArray(16 * 1024)
                    FileOutputStream(part).use { out ->
                        body.byteStream().use { input ->
                            while (true) {
                                job.ensureActive()
                                val read =
                                    try {
                                        input.read(buffer)
                                    } catch (e: IOException) {
                                        job.ensureActive()
                                        throw UpdateProblem(
                                            "Could not finish downloading update.",
                                            cause = e,
                                        )
                                    }
                                if (read < 0) break
                                if (read == 0) continue
                                total += read
                                if (total > config.maxApkBytes) {
                                    throw UpdateProblem(
                                        "Update package exceeded the maximum allowed size."
                                    )
                                }
                                digest.update(buffer, 0, read)
                                out.write(buffer, 0, read)
                                val now = System.nanoTime()
                                if (now - lastReport >= PROGRESS_INTERVAL_NANOS) {
                                    lastReport = now
                                    onProgress(total, declaredLength)
                                }
                            }
                        }
                        out.fd.sync()
                    }
                    if (total == 0L) {
                        throw UpdateProblem("Update download was empty.")
                    }
                    if (!MessageDigest.isEqual(digest.digest(), expectedBytes)) {
                        throw UpdateProblem("Downloaded update failed checksum verification.")
                    }
                    onProgress(total, declaredLength ?: total)
                }
                if (target.exists()) target.delete()
                if (!part.renameTo(target)) {
                    throw UpdateProblem("Could not finalize downloaded update.")
                }
                target
            } catch (t: Throwable) {
                part.delete()
                throw t
            }
        }

    /**
     * Executes a GET with bounded manual redirect validation and keeps the coroutine's cancellation
     * hook attached to `Call.cancel()` for the full response body lifetime, so cancelling a stalled
     * download closes the underlying socket immediately.
     */
    private suspend fun <T> withValidatedResponse(
        initialUrl: String,
        apiHeaders: Map<String, String>,
        block: (Response) -> T,
    ): T {
        var current = initialUrl.toHttpUrlOrNull() ?: throw UpdateProblem("Invalid update URL.")
        if (!ReleaseMetadataParser.isAllowedHttpUrl(current, config)) {
            throw UpdateProblem("Refused untrusted update URL.")
        }
        val apiOriginUrl = config.apiOrigin.toHttpUrlOrNull()
        val job = currentCoroutineContext().job
        for (hop in 0..MAX_REDIRECTS) {
            job.ensureActive()
            val reqBuilder = Request.Builder().url(current).header("User-Agent", userAgent)
            // Send GitHub API headers only to the API origin, never to CDN redirect targets.
            if (
                apiHeaders.isNotEmpty() &&
                    apiOriginUrl != null &&
                    current.scheme == apiOriginUrl.scheme &&
                    current.host.equals(apiOriginUrl.host, ignoreCase = true) &&
                    current.port == apiOriginUrl.port
            ) {
                for ((k, v) in apiHeaders) reqBuilder.header(k, v)
            }
            val call = client.newCall(reqBuilder.build())
            val finished = AtomicBoolean(false)
            val outcome: Any? = coroutineScope {
                val watcher =
                    launch(start = CoroutineStart.UNDISPATCHED) {
                        try {
                            awaitCancellation()
                        } finally {
                            if (!finished.get()) call.cancel()
                        }
                    }
                try {
                    val response =
                        try {
                            call.execute()
                        } catch (e: IOException) {
                            job.ensureActive()
                            throw UpdateProblem("Could not reach GitHub for updates.", cause = e)
                        }
                    if (response.code in REDIRECT_CODES) {
                        val location = response.header("Location")
                        response.close()
                        finished.set(true)
                        if (location.isNullOrBlank()) {
                            throw UpdateProblem("Update redirect had no destination.")
                        }
                        val next =
                            current.resolve(location)
                                ?: throw UpdateProblem("Update redirect destination was invalid.")
                        if (current.isHttps && !next.isHttps) {
                            throw UpdateProblem("Refused insecure update redirect.")
                        }
                        if (!ReleaseMetadataParser.isAllowedHttpUrl(next, config)) {
                            throw UpdateProblem("Refused untrusted update redirect.")
                        }
                        if (hop == MAX_REDIRECTS) {
                            throw UpdateProblem("Too many redirects while fetching update.")
                        }
                        next
                    } else {
                        val value = response.use(block)
                        finished.set(true)
                        ResponseValue(value)
                    }
                } finally {
                    watcher.cancel()
                }
            }
            when (outcome) {
                is HttpUrl -> {
                    current = outcome
                    continue
                }
                is ResponseValue<*> -> {
                    @Suppress("UNCHECKED_CAST")
                    return outcome.value as T
                }
            }
        }
        throw UpdateProblem("Too many redirects while fetching update.")
    }

    private fun readTextCapped(response: Response, maxBytes: Long): String {
        val body = response.body ?: throw UpdateProblem("Empty response from update server.")
        val declared = body.contentLength()
        if (declared > maxBytes) {
            throw UpdateProblem("Update response exceeded the maximum allowed size.")
        }
        val out = ByteArrayOutputStream()
        val buffer = ByteArray(4096)
        var total = 0L
        body.byteStream().use { input ->
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                total += read
                if (total > maxBytes) {
                    throw UpdateProblem("Update response exceeded the maximum allowed size.")
                }
                out.write(buffer, 0, read)
            }
        }
        return out.toString(Charsets.UTF_8.name())
    }

    private fun parseRetryAfterMillis(response: Response): Long? {
        response
            .header("Retry-After")
            ?.trim()
            ?.toLongOrNull()
            ?.takeIf { it > 0L }
            ?.let { seconds ->
                return (seconds * 1000L).coerceAtMost(UpdatePolicy.MAX_FAILURE_BACKOFF_MILLIS)
            }
        response.header("X-RateLimit-Reset")?.trim()?.toLongOrNull()?.let { resetEpochSeconds ->
            val wait = resetEpochSeconds * 1000L - System.currentTimeMillis()
            if (wait > 0L) return wait.coerceAtMost(UpdatePolicy.MAX_FAILURE_BACKOFF_MILLIS)
        }
        return null
    }

    private class ResponseValue<T>(val value: T)

    companion object {
        private const val MAX_REDIRECTS = 5
        private const val GITHUB_API_VERSION = "2022-11-28"
        private const val PROGRESS_INTERVAL_NANOS = 100_000_000L
        private val REDIRECT_CODES = setOf(301, 302, 303, 307, 308)
    }
}
