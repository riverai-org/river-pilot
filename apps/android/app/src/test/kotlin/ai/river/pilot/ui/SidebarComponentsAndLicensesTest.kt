package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.WebSocketConnection
import android.app.Application
import android.content.ComponentCallbacks2
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertContentDescriptionEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.unit.dp
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.encodeToString
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class SidebarComponentsAndLicensesTest {
    @get:Rule val compose = createComposeRule()

    @After
    fun tearDown() {
        ThirdPartyNotices.reset()
        clearPictureCache()
    }

    @Test
    fun chiefShortcutAnnouncesUnreadUntilOpened() {
        val unread = mutableStateOf(true)
        compose.setContent {
            RiverPilotTheme { ChiefButton(unread.value) { unread.value = false } }
        }
        val button = compose.onNodeWithTag("chief-card")
        button.assertContentDescriptionEquals("Chief of Staff")
        assertEquals(
            "Unread",
            button.fetchSemanticsNode().config[SemanticsProperties.StateDescription],
        )
        button.performClick()
        assertFalse(
            button.fetchSemanticsNode().config.contains(SemanticsProperties.StateDescription)
        )
    }

    @Test
    fun thirdPartyLicensesShowsMissingNoticeInCheckoutBuildAndCachesLoad() {
        val assets = RuntimeEnvironment.getApplication().assets
        val first = runBlocking { ThirdPartyNotices.load(assets) }
        assertEquals(ThirdPartyNotices.State.Missing, first)
        assertEquals(ThirdPartyNotices.State.Missing, ThirdPartyNotices.loaded)

        var backed = false
        compose.setContent {
            RiverPilotTheme { ThirdPartyLicensesScreen(onBack = { backed = true }) }
        }
        compose
            .onNodeWithText(
                "A build from a checkout carries no THIRD-PARTY-NOTICES.txt; release builds bundle it."
            )
            .assertIsDisplayed()
        compose.onNodeWithTag("third-party-notices").assertIsDisplayed()
        assertEquals(false, backed)
    }

    @Test
    @Suppress("DEPRECATION")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun hostPictureRetriesAfterFailureOpensFullscreenAndRespectsTrimMemory() {
        val attempts = AtomicInteger(0)
        val frames = Channel<String>(Channel.UNLIMITED)
        val pngDataUrl =
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
        val socket =
            object : WebSocketConnection {
                override suspend fun send(text: String) {
                    val frame =
                        ai.river.pilot.kit.RiverPilotJson.parseToJsonElement(text).jsonObject
                    val call = frame.getValue("call").jsonPrimitive.content
                    val host = frame.getValue("host").jsonPrimitive.content
                    val id = frame.getValue("id")
                    val reply =
                        when (call) {
                            "read_image" -> {
                                if (attempts.incrementAndGet() == 1) {
                                    buildJsonObject {
                                        put("type", "error")
                                        put("host", host)
                                        put("id", id)
                                        put("error", "temporary failure")
                                    }
                                } else {
                                    buildJsonObject {
                                        put("type", "result")
                                        put("host", host)
                                        put("id", id)
                                        put(
                                            "result",
                                            buildJsonObject {
                                                put("path", "chart.png")
                                                put("url", pngDataUrl)
                                            },
                                        )
                                    }
                                }
                            }
                            else ->
                                buildJsonObject {
                                    put("type", "result")
                                    put("host", host)
                                    put("id", id)
                                    put(
                                        "result",
                                        buildJsonObject {
                                            putJsonArray("threads") {}
                                            putJsonArray("items") {}
                                            putJsonArray("queued") {}
                                        },
                                    )
                                }
                        }
                    frames.trySend(reply.toString())
                }

                override suspend fun receive(): String = frames.receive()

                override suspend fun ping() = Unit

                override fun close() {
                    frames.close()
                }
            }

        val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
        val relay =
            RelayClient(
                "wss://pic.invalid/client",
                { socket },
                Dispatchers.Default.limitedParallelism(1),
            )
        val store = ThreadStore(relay, scope, Dispatchers.Default)
        try {
            compose.runOnUiThread { store.start() }
            frames.trySend(
                """{"type":"hosts","hosts":[{"id":"mac","name":"Mac","protocol":1,"version":"1.0"}]}"""
            )
            compose.waitUntil(5_000) {
                ShadowLooper.idleMainLooper()
                store.host("mac")?.online == true
            }

            compose.setContent {
                RiverPilotTheme {
                    HostPicture(
                        source = PictureSource(store, "mac", "/repo"),
                        path = "chart.png",
                        description = "Chart",
                    )
                }
            }

            compose.waitUntil(5_000) {
                ShadowLooper.idleMainLooper()
                compose.onNodeWithTag("picture-failed").let {
                    runCatching { it.assertIsDisplayed() }.isSuccess
                }
            }

            compose.onNodeWithText("Try again").performClick()
            compose.waitUntil(5_000) {
                ShadowLooper.idleMainLooper()
                runCatching { compose.onNodeWithTag("picture").assertIsDisplayed() }.isSuccess
            }
            assertEquals(2, attempts.get())

            // The explicit close control leaves the image itself available for zoom gestures.
            compose.onNodeWithTag("picture").performClick()
            compose.waitForIdle()
            compose.onNodeWithTag("picture-whole", useUnmergedTree = true).assertExists()
            compose.onNodeWithContentDescription("Save image").assertIsDisplayed()
            compose.onNodeWithContentDescription("Close image preview").performClick()
            compose.waitForIdle()
            compose.onNodeWithTag("picture-whole", useUnmergedTree = true).assertDoesNotExist()

            // Trim memory evicts cached bitmaps without error.
            trimPictureCache(ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW)
            trimPictureCache(ComponentCallbacks2.TRIM_MEMORY_BACKGROUND)
        } finally {
            runBlocking { relay.close() }
            scope.cancel()
        }
    }

    @Test
    fun idleFoldingRemainsIndependentOfObsoleteSidebarPreference() {
        val old = "2026-01-01T00:00:00Z"
        val threads =
            listOf(
                RiverPilotThread(
                    id = "waiting",
                    title = "Needs input",
                    cwd = "/repo",
                    model = "",
                    placement = Placement.Active,
                    position = 0,
                    status = ThreadStatus.Waiting,
                    unread = false,
                )
            ) +
                (0 until 6).map { index ->
                    RiverPilotThread(
                        id = "idle-$index",
                        title = "Quiet thread $index",
                        cwd = "/repo",
                        model = "",
                        placement = Placement.Active,
                        position = index + 1,
                        parent = if (index == 5) "idle-4" else null,
                        lastUsedAt = old,
                        status = ThreadStatus.Idle,
                        unread = false,
                    )
                }
        val snapshotJson =
            RiverPilotJson.encodeToString(
                Snapshot(
                    threads = threads,
                    items = emptyList(),
                    queued = emptyList(),
                    alerts = emptyMap(),
                )
            )
        val frames = Channel<String>(Channel.UNLIMITED)
        val socket =
            object : WebSocketConnection {
                override suspend fun send(text: String) {
                    val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
                    val call = frame["call"]?.jsonPrimitive?.content ?: return
                    val host = frame["host"]?.jsonPrimitive?.content ?: return
                    val id = frame["id"] ?: return
                    val result = if (call == "snapshot") snapshotJson else "{}"
                    frames.trySend("""{"type":"result","host":"$host","id":$id,"result":$result}""")
                }

                override suspend fun receive(): String = frames.receive()

                override suspend fun ping() = Unit

                override fun close() {
                    frames.close()
                }
            }

        val app = RuntimeEnvironment.getApplication() as Application
        val relay =
            RelayClient(
                "wss://fold.invalid/client",
                { socket },
                Dispatchers.Default.limitedParallelism(1),
            )
        app.getSharedPreferences("river-pilot", 0)
            .edit()
            .putBoolean("sidebarNeedsYou", true)
            .apply()
        val model = AppModel(app, relay)
        try {
            assertTrue(model.foldIdleThreads)
            model.chooseOrderingHost("mac")
            compose.runOnUiThread { model.store.start() }
            frames.trySend(
                """{"type":"hosts","hosts":[{"id":"mac","name":"Workstation","protocol":1,"version":"1.0"}]}"""
            )
            compose.setContent {
                RiverPilotTheme {
                    if (model.showSettings) {
                        SettingsScreen(model, onDone = { model.showSettings = false })
                    } else {
                        ThreadListScreen(
                            model = model,
                            placement = Placement.Active,
                            bottomClearance = 0.dp,
                            onShowActive = {},
                        )
                    }
                }
            }
            compose.waitUntil(5_000) {
                ShadowLooper.idleMainLooper()
                model.store.host("mac")?.hasCurrentSnapshot == true
            }
            compose.waitForIdle()

            // Five families contain six rows. The control counts rows and stays under the titles.
            val foldControl = compose.onNodeWithTag("fold-quiet-mac/active/waiting")
            val title = compose.onNodeWithText("Needs input", useUnmergedTree = true)
            val titleLeft = title.assertIsDisplayed().fetchSemanticsNode().boundsInRoot.left
            fun assertLabel(text: String) {
                foldControl.assertIsDisplayed().assertTextContains(text)
                val label = compose.onNodeWithText(text, useUnmergedTree = true)
                assertEquals(titleLeft, label.fetchSemanticsNode().boundsInRoot.left, 1f)
            }
            fun controlTop() = foldControl.fetchSemanticsNode().boundsInRoot.top
            assertLabel("6 quiet threads")
            val folded = controlTop()
            compose.onNodeWithText("Quiet thread 0").assertDoesNotExist()
            compose.mainClock.autoAdvance = false
            fun toggle() {
                foldControl.performSemanticsAction(SemanticsActions.OnClick)
                compose.runOnUiThread {
                    androidx.compose.runtime.snapshots.Snapshot.sendApplyNotifications()
                }
                compose.mainClock.advanceTimeByFrame()
                compose.waitForIdle()
                compose.mainClock.advanceTimeBy(96)
            }
            toggle()
            val opening = controlTop()
            compose.mainClock.advanceTimeBy(300)
            val full = controlTop()
            assertTrue(opening > folded && opening < full)
            assertLabel("Show fewer")
            compose.onNodeWithText("Quiet thread 0").assertIsDisplayed()
            compose.onNodeWithText("Quiet thread 5").assertIsDisplayed()
            toggle()
            var closing = controlTop()
            assertTrue(closing > folded && closing < full)
            // Follow the handoff back to the lazy rows, not only the settled state.
            repeat(14) {
                compose.mainClock.advanceTimeByFrame()
                val next = controlTop()
                assertTrue("Fold jumped from $closing to $next", next in folded..closing)
                closing = next
            }
            assertEquals(folded, closing, 0.01f)
            compose.mainClock.autoAdvance = true
            compose.waitForIdle()
            assertLabel("6 quiet threads")
            compose.onNodeWithText("Quiet thread 0").assertDoesNotExist()

            // Open Settings and turn Fold idle threads OFF.
            compose.runOnUiThread { model.showSettings = true }
            compose.waitForIdle()
            compose.onNodeWithTag("settings-appearance").performScrollTo().performClick()
            compose
                .onNodeWithTag("fold-idle-threads")
                .performScrollTo()
                .assertIsOn()
                .performClick()
                .assertIsOff()
            assertFalse(model.foldIdleThreads)

            // Return to ThreadListScreen: all quiet threads stay visible and the fold control
            // is gone.
            compose.runOnUiThread { model.showSettings = false }
            compose.waitForIdle()
            compose.onNodeWithText("Quiet thread 0").assertIsDisplayed()
            foldControl.assertDoesNotExist()

            compose.onNodeWithText("Needs input").assertIsDisplayed()
            compose.onNodeWithTag("focus-all").assertDoesNotExist()
            compose.onNodeWithTag("focus-needs-you").assertDoesNotExist()
        } finally {
            runBlocking {
                model.close()
                relay.close()
            }
        }
    }
}
