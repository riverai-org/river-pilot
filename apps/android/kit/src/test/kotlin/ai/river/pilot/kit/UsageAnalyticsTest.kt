package ai.river.pilot.kit

import java.io.IOException
import java.util.UUID
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import org.junit.Rule
import org.junit.rules.TemporaryFolder

class UsageAnalyticsTest {
    @get:Rule val temporary = TemporaryFolder()
    private val token = "A0".repeat(16)
    private val device = UUID.randomUUID()
    private val batches = mutableListOf<String>()

    private fun String.events() = Json.parseToJsonElement(this).jsonArray.map { it.jsonObject }

    private val JsonObject.properties
        get() = getValue("properties").jsonObject

    private fun TestScope.client(
        now: () -> Long = { testScheduler.currentTime },
        post: suspend () -> UsageOutcome = { UsageOutcome.Sent },
    ) =
        assertNotNull(
            UsageAnalytics.configured(
                backgroundScope,
                token,
                "43",
                { device },
                now,
                StandardTestDispatcher(testScheduler),
            ) {
                UsageTransport {
                    batches += it
                    post()
                }
            }
        )

    @Test
    fun disabledHasNoIdentityTransportOrTimer() = runTest {
        for (invalid in listOf("", " ", "not-a-token", "Z".repeat(32), "$token ", token.drop(1))) {
            val sink =
                UsageAnalytics.configured(
                    backgroundScope,
                    invalid,
                    "43",
                    { error("identity") },
                    now = { error("clock") },
                    transport = { error("transport") },
                )
            assertNull(sink)
            sink?.track(UsageEvent.AppOpened)
            sink?.backgrounded()
        }
        assertNull(UsageAnalytics.create(backgroundScope, "", "43") { error("disk access") })
    }

    @Test
    fun identityIsRandomPrivateAndNotAnEventOutbox() {
        val directory = temporary.newFolder()
        val id = UsageAnalytics.installationId(directory)
        assertEquals(4, id.version())
        assertEquals(id, UsageAnalytics.installationId(directory))
        assertNotEquals(id, UsageAnalytics.installationId(temporary.newFolder()))
        directory.listFiles()!!.single().writeText("private-account")
        assertNotEquals(id, UsageAnalytics.installationId(directory))
    }

    @Test
    fun viewDeduplicationFlushDelayAndBackground() = runTest {
        val usage = client()
        val screen = UsageEvent.ViewOpened(UsageEvent.Screen.Docs)
        usage.track(UsageEvent.AppOpened)
        usage.track(screen)
        advanceTimeBy(999)
        usage.track(screen)
        advanceTimeBy(1)
        usage.track(screen)
        advanceTimeBy(9_000)
        assertTrue(batches.isEmpty())
        runCurrent()
        val events = batches.single().events()
        assertEquals(
            listOf("app_opened", "view_opened", "view_opened"),
            events.map { it.getValue("event").jsonPrimitive.content },
        )
        assertEquals(
            listOf(0L, 0L, 1000L).map { JsonPrimitive(it) },
            events.map { it.properties["time"] },
        )
        assertEquals(3, events.map { it.properties["\$insert_id"] }.distinct().size)
        usage.track(UsageEvent.AppForegrounded)
        usage.backgrounded()
        runCurrent()
        assertEquals(2, batches.size)
    }

    @Test
    fun retriesKeepIdsAndBackoffEvenWhenMoreArrive() = runTest {
        val usage = client {
            when (batches.size) {
                1 -> throw IOException("offline")
                2 -> UsageOutcome.Retry
                else -> UsageOutcome.Refused
            }
        }
        repeat(50) { usage.track(UsageEvent.QuestionAnswered) }
        runCurrent()
        usage.track(UsageEvent.AppOpened)
        usage.backgrounded()
        advanceTimeBy(120_000)
        assertEquals(1, batches.size)
        runCurrent()
        assertEquals(batches.first(), batches[1])
        advanceTimeBy(120_000)
        runCurrent()
        assertEquals(batches.first(), batches[2])
        assertEquals(1, batches.last().events().size)
        advanceTimeBy(240_000)
        assertEquals(4, batches.size)
    }

    @Test
    fun concurrentArrivalsEvictOldestWithoutDroppingNewRowsOrStartingAnotherSender() = runTest {
        val gate = CompletableDeferred<Unit>()
        val usage = client {
            gate.await()
            UsageOutcome.Sent
        }
        repeat(50) { usage.track(UsageEvent.AppOpened) }
        runCurrent()
        repeat(501) {
            usage.track(if (it == 0) UsageEvent.AppForegrounded else UsageEvent.QuestionAnswered)
        }
        usage.backgrounded()
        runCurrent()
        assertEquals(1, batches.size)
        gate.complete(Unit)
        runCurrent()
        val kept = batches.drop(1).flatMap { it.events() }
        assertEquals(500, kept.size)
        assertEquals(11, batches.size)
        assertTrue(kept.all { it["event"] == JsonPrimitive("question_answered") })
    }

    @Test
    fun expirationAndCancellationDoNotReplayIntoANewClient() = runTest {
        var clock = 0L
        val gate = CompletableDeferred<Unit>()
        var cancelled = false
        val usage =
            client(now = { clock }) {
                try {
                    gate.await()
                } finally {
                    cancelled = true
                }
                UsageOutcome.Sent
            }
        usage.track(UsageEvent.AppOpened)
        clock = 5 * 86_400_000L + 1
        usage.backgrounded()
        runCurrent()
        assertTrue(batches.isEmpty())
        usage.track(UsageEvent.QuestionAnswered)
        usage.backgrounded()
        runCurrent()
        usage.track(UsageEvent.DictationStarted)
        backgroundScope.cancel()
        runCurrent()
        assertTrue(cancelled)
        assertEquals(1, batches.size)
        val fresh = TestScope(testScheduler)
        fresh.client().backgrounded()
        runCurrent()
        assertEquals(1, batches.size)
        fresh.cancel()
    }

    // Same action sequence as RiverPilotKit's theStoreReportsActionsWithoutTheirContent.
    @Test
    fun sendAndRenameExcludeAutomaticReadAndContent() = runTest {
        val caps = JsonObject(mapOf("titleEdits" to JsonPrimitive(true)))
        val snapshot = JsonObject(Fixtures.snapshotJson() + ("capabilities" to caps))
        val harness =
            Harness(
                this,
                responder = { frame ->
                    if (frame["call"] == JsonPrimitive("snapshot")) FakeHost.result(frame, snapshot)
                    else FakeHost.responder()(frame)
                },
            )
        val usage = client()
        harness.store.usage = usage
        harness.connect(this)
        harness.store.send(Fixtures.MAC, Fixtures.SHIP, "private prompt", "private request").join()
        harness.store.performAction(Fixtures.MAC, Action.SetTitle(Fixtures.SHIP, "private title"))
        harness.store.performAction(Fixtures.MAC, Action.SetUnread(Fixtures.SHIP, false))
        usage.backgrounded()
        runCurrent()
        val body = batches.single()
        assertFalse(body.contains("private"))
        val rows = body.events()
        assertEquals(
            listOf("message_sent", "thread_menu_action"),
            rows.map { it.getValue("event").jsonPrimitive.content },
        )
        assertEquals(JsonPrimitive(0), rows.first().properties["attachments"])
        assertEquals(JsonPrimitive(false), rows.first().properties["after_turn"])
        assertEquals(JsonPrimitive("rename"), rows.last().properties["action"])
    }

    @Test
    fun storeNeverSerializesMessageAttachmentAnswerOrIdentifiers() = runTest {
        val harness = Harness(this)
        val usage = client()
        val store = harness.store
        store.usage = usage
        harness.connect(this)
        val secret = "sensitive-内容"
        val files = List(15) { Attachment("/$secret/path", "$secret.png", "image/png") }
        store.send(Fixtures.MAC, secret, secret, secret, Delivery.QueueAfterTurn, files)
        store.answer(Fixtures.MAC, secret, secret, mapOf(secret to Answer(text = secret)))
        store.performAction(Fixtures.MAC, Action.Approve(secret, secret, false))
        usage.backgrounded()
        runCurrent()
        val body = batches.single()
        assertFalse(body.contains(secret))
        assertFalse(body.contains(Fixtures.MAC))
        val events = body.events()
        assertEquals(
            listOf("message_sent", "question_answered", "approval_answered"),
            events.map { it.getValue("event").jsonPrimitive.content },
        )
        val expected =
            listOf(
                mapOf("attachments" to JsonPrimitive(10), "after_turn" to JsonPrimitive(true)),
                emptyMap(),
                mapOf("allow" to JsonPrimitive(false)),
            )
        for ((index, row) in events.withIndex()) {
            assertEquals(setOf("event", "properties"), row.keys)
            val props = row.properties
            val insert = props.getValue("\$insert_id").jsonPrimitive.content
            assertEquals(4, UUID.fromString(insert).version())
            assertEquals(
                JsonObject(
                    expected[index] +
                        mapOf(
                            "token" to JsonPrimitive(token.lowercase()),
                            "time" to JsonPrimitive(0),
                            "\$device_id" to JsonPrimitive(device.toString()),
                            "distinct_id" to JsonPrimitive("\$device:$device"),
                            "\$insert_id" to JsonPrimitive(insert),
                            "\$os" to JsonPrimitive("Android"),
                            "\$app_version_string" to JsonPrimitive("43"),
                        )
                ),
                props,
            )
        }
    }

    @Test
    fun isolatedHttpDoesNotFollowRedirectsKeepCookiesOrRetryPermanentRefusals() = runBlocking {
        MockWebServer().use { server ->
            val path = "/track?ip=0&verbose=1"
            val sender = UsageHttp(server.url(path).toString())
            for ((status, expected) in
                listOf(
                    200 to UsageOutcome.Sent,
                    302 to UsageOutcome.Refused,
                    400 to UsageOutcome.Refused,
                    429 to UsageOutcome.Retry,
                    503 to UsageOutcome.Retry,
                )) {
                server.enqueue(
                    MockResponse()
                        .setResponseCode(status)
                        .setHeader("Set-Cookie", "private=yes")
                        .setHeader("Location", server.url("/elsewhere"))
                        .setBody("""{"status":1}""")
                )
                assertEquals(expected, sender.post("[]"))
                val request = server.takeRequest()
                assertEquals("POST", request.method)
                assertEquals(path, request.path)
                assertEquals("river-pilot-android", request.getHeader("User-Agent"))
                assertEquals("application/json", request.getHeader("Accept"))
                assertEquals("[]", request.body.readUtf8())
                assertNull(request.getHeader("Cookie"))
                assertNull(request.getHeader("Authorization"))
            }
            server.enqueue(MockResponse().setBody("""{"status":0,"error":"do not log"}"""))
            assertEquals(UsageOutcome.Refused, sender.post("[]"))
            assertEquals(6, server.requestCount)
        }
    }
}
