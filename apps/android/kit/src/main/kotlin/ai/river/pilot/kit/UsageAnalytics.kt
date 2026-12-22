package ai.river.pilot.kit

import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject
import okhttp3.Call
import okhttp3.Callback
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response

fun interface UsageSink {
    fun track(event: UsageEvent)

    fun backgrounded() {}
}

/** Owned by the model's main dispatcher, like ThreadStore. Only immutable snapshots cross to IO. */
class UsageAnalytics
private constructor(
    private val scope: CoroutineScope,
    private val token: String,
    private val version: String,
    private val now: () -> Long,
    private val io: CoroutineDispatcher,
    install: () -> UUID,
    transport: () -> UsageTransport,
) : UsageSink {
    private val device by lazy(install)
    private val sender by lazy(transport)

    private class Waiting(val event: UsageEvent, val at: Long) {
        val id by lazy { UUID.randomUUID().toString() }
    }

    private val waiting = ArrayDeque<Waiting>()
    private var lastScreen: Waiting? = null
    private var timer: Job? = null
    private var sending = false

    override fun track(event: UsageEvent) {
        if (!scope.isActive) return
        val entry = Waiting(event, now())
        if (event is UsageEvent.ViewOpened) {
            val last = lastScreen
            if (last?.event == event && entry.at - last.at in 0L..<1_000L) return
            lastScreen = entry
        }
        if (waiting.size == LIMIT) waiting.removeFirst()
        waiting.addLast(entry)
        if (waiting.size >= BATCH) schedule(0) else if (timer == null) schedule(10_000)
    }

    override fun backgrounded() {
        if (waiting.isNotEmpty()) schedule(0)
    }

    private fun schedule(after: Long) {
        if (sending) return
        timer?.cancel()
        val scheduled =
            scope.launch(start = CoroutineStart.LAZY) {
                delay(after)
                timer = null
                sending = true
                try {
                    while (waiting.isNotEmpty()) {
                        val cutoff = now() - FIVE_DAYS
                        waiting.removeAll { it.at < cutoff }
                        val batch = waiting.take(BATCH)
                        if (batch.isEmpty()) break
                        if (send(batch) == UsageOutcome.Retry) {
                            // Neither a background transition nor more arrivals bypass backoff.
                            delay(120_000)
                        } else {
                            // Overflow during the request may already have evicted some of these.
                            waiting.removeAll(batch.toSet())
                        }
                    }
                } finally {
                    sending = false
                }
            }
        timer = scheduled
        scheduled.start()
    }

    private suspend fun send(batch: List<Waiting>): UsageOutcome =
        withContext(io) {
            try {
                val events =
                    batch.mapNotNull { entry ->
                        val (name, fields) =
                            UsageAllowlist.encode(entry.event) ?: return@mapNotNull null
                        buildJsonObject {
                            put("event", name)
                            putJsonObject("properties") {
                                fields.forEach { (key, value) -> put(key, value) }
                                put("token", token)
                                put("\$device_id", device.toString())
                                put("distinct_id", "\$device:$device")
                                put("time", entry.at)
                                put("\$insert_id", entry.id)
                                put("\$os", "Android")
                                put("\$app_version_string", version)
                            }
                        }
                    }
                if (events.isEmpty()) UsageOutcome.Refused
                else sender.post(JsonArray(events).toString())
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                // Storage and transport failures must not reach the store, UI or logs.
                UsageOutcome.Retry
            }
        }

    companion object {
        private const val BATCH = 50
        private const val LIMIT = 500
        private const val FIVE_DAYS = 5 * 24 * 60 * 60 * 1000L

        fun create(
            scope: CoroutineScope,
            token: String,
            version: String,
            directory: () -> File,
        ): UsageSink? = configured(scope, token, version, install = { installationId(directory()) })

        internal fun configured(
            scope: CoroutineScope,
            token: String,
            version: String,
            install: () -> UUID,
            now: () -> Long = System::currentTimeMillis,
            io: CoroutineDispatcher = Dispatchers.IO,
            transport: () -> UsageTransport = { UsageHttp() },
        ): UsageSink? {
            if (!token.matches(Regex("[0-9a-fA-F]{32}"))) return null
            return UsageAnalytics(scope, token.lowercase(), version, now, io, install, transport)
        }

        internal fun installationId(directory: File): UUID {
            val file = File(directory, "usage-install")
            if (file.exists()) {
                val value = file.readText()
                val kept = runCatching { UUID.fromString(value) }.getOrNull()
                if (kept != null && kept.toString() == value && kept.version() == 4) return kept
            }
            return UUID.randomUUID().also { file.writeText(it.toString()) }
        }
    }
}

internal enum class UsageOutcome {
    Sent,
    Refused,
    Retry,
}

internal fun interface UsageTransport {
    suspend fun post(body: String): UsageOutcome
}

/**
 * Fresh pool, no Pilot credentials, cookies, persistent cache, redirects or transparent retries.
 */
internal class UsageHttp(
    private val endpoint: String = "https://api.mixpanel.com/track?ip=0&verbose=1"
) : UsageTransport {
    private val client =
        OkHttpClient.Builder()
            .callTimeout(30, TimeUnit.SECONDS)
            .followRedirects(false)
            .retryOnConnectionFailure(false)
            .build()

    override suspend fun post(body: String): UsageOutcome =
        suspendCancellableCoroutine { continuation ->
            val request =
                Request.Builder()
                    .url(endpoint)
                    .header("User-Agent", "river-pilot-android")
                    .header("Accept", "application/json")
                    .post(body.toRequestBody("application/json".toMediaType()))
                    .build()
            val call = client.newCall(request)
            continuation.invokeOnCancellation { call.cancel() }
            call.enqueue(
                object : Callback {
                    override fun onFailure(call: Call, e: IOException) =
                        continuation.resume(UsageOutcome.Retry)

                    override fun onResponse(call: Call, response: Response) {
                        val result =
                            try {
                                response.use {
                                    when {
                                        it.code == 429 || it.code in 500..599 -> UsageOutcome.Retry
                                        !it.isSuccessful -> UsageOutcome.Refused
                                        else -> {
                                            val text = it.peekBody(4096).string()
                                            val answer =
                                                runCatching {
                                                        Json.parseToJsonElement(text) as? JsonObject
                                                    }
                                                    .getOrNull()
                                            if (answer?.get("status") == JsonPrimitive(0))
                                                UsageOutcome.Refused
                                            else UsageOutcome.Sent
                                        }
                                    }
                                }
                            } catch (failure: IOException) {
                                UsageOutcome.Retry
                            }
                        continuation.resume(result)
                    }
                }
            )
        }
}
