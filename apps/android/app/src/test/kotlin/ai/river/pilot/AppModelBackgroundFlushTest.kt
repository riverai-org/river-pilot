package ai.river.pilot

import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.WebSocketConnection
import ai.river.pilot.ui.fastRelayTiming
import android.app.Application
import java.io.File
import java.io.IOException
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.LockSupport
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.junit.After
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class AppModelBackgroundFlushTest {
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    @After
    fun tearDown() {
        runBlocking { for (model in models) model.close() }
        models.clear()
    }

    private fun settled(timeoutMillis: Long = 10_000, check: () -> Boolean) {
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMillis)
        while (true) {
            ShadowLooper.idleMainLooper()
            if (check()) return
            if (System.nanoTime() >= deadline) {
                fail("Condition not satisfied within ${timeoutMillis}ms")
            }
            LockSupport.parkNanos(TimeUnit.MILLISECONDS.toNanos(1))
        }
    }

    @Test
    fun backgroundingFlushesStreamingConversationCachePromptly() {
        val epA =
            RiverPilotAddress.Iroh(
                "a".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.1:7842"),
            )
        val pairingA = DirectPairing(null, epA, "host-a", "Ada's Mac", "dev-a")
        PairingPreferences(app).save(pairingA)

        val snapshotResult =
            """{"threads":[{"id":"t1","title":"Live","cwd":"/tmp","model":"m","placement":"active","position":0,"status":"running","unread":false}],"items":[],"queued":[],"alerts":{}}"""
        val pageResult =
            """{"threadId":"t1","items":[{"id":"u1","seq":1,"threadId":"t1","kind":"user","text":"Hi","state":"complete"}]}"""

        val incoming = Channel<String>(Channel.UNLIMITED)
        val conn =
            object : WebSocketConnection {
                override val keepsItselfAlive: Boolean = true

                override suspend fun send(text: String) {
                    val obj = RiverPilotJson.parseToJsonElement(text).jsonObject
                    val host = obj["host"]?.jsonPrimitive?.content ?: return
                    val id = obj["id"]?.jsonPrimitive?.long ?: return
                    when (obj["call"]?.jsonPrimitive?.content) {
                        "snapshot" ->
                            incoming.trySend(
                                """{"type":"result","host":"$host","id":$id,"result":$snapshotResult}"""
                            )
                        "transcript_page" ->
                            incoming.trySend(
                                """{"type":"result","host":"$host","id":$id,"result":$pageResult}"""
                            )
                    }
                }

                override suspend fun receive(): String =
                    incoming.receiveCatching().getOrNull() ?: throw IOException("closed")

                override suspend fun ping() = Unit

                override fun close() {
                    incoming.close()
                }
            }

        val model =
            AppModel(
                app,
                network = {},
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission = Admission(conn, pairingA)
                    }
                },
                timing = fastRelayTiming,
                backgroundPauseDelayMillis = 60_000L,
            )
        models.add(model)

        val key = ThreadKey("host-a", "t1")
        model.start()
        incoming.trySend(
            """{"type":"hosts","hosts":[{"id":"host-a","name":"Ada's Mac","protocol":1,"version":"1.0"}]}"""
        )
        settled { model.store.host("host-a")?.snapshot != null }
        model.store.ensureTranscript(key)
        settled { model.store.transcript(key).loaded }

        // Deliver a streaming delta that would otherwise wait 2.5s before writing to disk.
        incoming.trySend(
            """{"type":"event","host":"host-a","event":"river-pilot-event","payload":{"kind":"item","threadId":"t1","item":{"id":"a1","threadId":"t1","kind":"assistant","text":"Persisted on background","state":"running"}}}"""
        )
        settled {
            model.store.transcript(key).items.any {
                it.id == "a1" && it.text == "Persisted on background"
            }
        }

        // Backgrounding immediately triggers store.flushCache() onto Dispatchers.IO.
        val started = System.nanoTime()
        model.backgrounded()
        val cacheRoot = File(app.noBackupFilesDir, "river-pilot-mobile")
        settled(timeoutMillis = 1_500) {
            cacheRoot
                .walkTopDown()
                .filter {
                    it.isFile && it.parentFile?.name == "threads" && !it.name.endsWith(".tmp")
                }
                .any { it.readText().contains("Persisted on background") }
        }
        val elapsedMs = TimeUnit.NANOSECONDS.toMillis(System.nanoTime() - started)
        assertTrue(
            "Expected background flush well before 2.5s streaming debounce, took ${elapsedMs}ms",
            elapsedMs < 1_500,
        )
    }

    @Test
    fun foregroundingOfflinePrunesExpiredSnoozeWithoutHostUpdate() {
        var now = 1_000_000L
        val model =
            AppModel(
                app,
                network = {},
                routes = {
                    object : DirectRoute {
                        override val hasConnectDeadline = false

                        override suspend fun admit(
                            request: RelayRequest,
                            claim: PairingClaim?,
                            confirm: (digits: String) -> Unit,
                        ): Admission = throw IOException("offline")
                    }
                },
                timing = fastRelayTiming,
                snoozeNowMillis = { now },
                autoDirectPair = false,
            )
        models.add(model)
        model.snoozes.snooze("host-a", "chief", "q1", untilEpochMillis = now + 3_600_000L)
        assertTrue(model.snoozes.isSnoozed("host-a", "chief", "q1"))

        // Device sleeps past the deadline while offline; no host snapshot or looper time advances.
        model.backgrounded()
        now += 3_600_000L + 1_000L
        model.foregrounded()

        assertFalse(model.snoozes.isSnoozed("host-a", "chief", "q1"))
        assertTrue(model.snoozes.state.value.until.isEmpty())
    }
}
