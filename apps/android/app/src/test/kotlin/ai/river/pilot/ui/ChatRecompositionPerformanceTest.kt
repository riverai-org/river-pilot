package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ToolCall
import ai.river.pilot.kit.TranscriptEntry
import android.app.Application
import android.view.View
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.ime
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.snapshots.Snapshot
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ChatRecompositionPerformanceTest {
    @get:Rule val compose = createComposeRule()

    private var host: MobileFixtureHost? = null
    private var relay: RelayClient? = null
    private var model: AppModel? = null
    private var rootView: View? = null

    private class RecordingObserver : ChatRecompositionObserver {
        val messages = ConcurrentHashMap<String, AtomicInteger>()
        val works = ConcurrentHashMap<String, AtomicInteger>()
        val viewport = AtomicInteger(0)
        val composer = AtomicInteger(0)
        val rootFleet = AtomicInteger(0)
        val rootTabsShell = AtomicInteger(0)
        val rootTabsContent = AtomicInteger(0)

        fun reset() {
            messages.clear()
            works.clear()
            viewport.set(0)
            composer.set(0)
            rootFleet.set(0)
            rootTabsShell.set(0)
            rootTabsContent.set(0)
        }

        override fun onMessageComposed(itemId: String) {
            messages.computeIfAbsent(itemId) { AtomicInteger(0) }.incrementAndGet()
        }

        override fun onWorkComposed(entryId: String) {
            works.computeIfAbsent(entryId) { AtomicInteger(0) }.incrementAndGet()
        }

        override fun onTranscriptViewportComposed() {
            viewport.incrementAndGet()
        }

        override fun onComposerComposed() {
            composer.incrementAndGet()
        }

        override fun onRootFleetComputed() {
            rootFleet.incrementAndGet()
        }

        override fun onRootTabsShellComposed() {
            rootTabsShell.incrementAndGet()
        }

        override fun onRootTabsContentComposed() {
            rootTabsContent.incrementAndGet()
        }
    }

    private fun settled(timeoutMillis: Long = 10_000, condition: () -> Boolean) {
        compose.waitForIdle()
        compose.waitUntil(timeoutMillis) {
            ShadowLooper.idleMainLooper()
            Snapshot.sendApplyNotifications()
            condition()
        }
    }

    private fun startApp(
        observer: RecordingObserver,
        onImeBottom: ((Int) -> Unit)? = null,
    ): Pair<MobileFixtureHost, AppModel> {
        val fixtureHost = MobileFixtureHost(newThreads = true, followUpQuestion = null)
        val url = "wss://127.0.0.1/client"
        val fixtureRelay =
            RelayClient(url, { fixtureHost }, Dispatchers.Default.limitedParallelism(1))
        PairingPreferences(RuntimeEnvironment.getApplication())
            .save(DirectPairing(url, ByteArray(32), fixtureHost.id, "Fixture Mac", "phone"))
        val currentModel = mutableStateOf<AppModel?>(null)
        compose.runOnUiThread {
            val started = AppModel(RuntimeEnvironment.getApplication(), fixtureRelay)
            started.store.start()
            currentModel.value = started
            model = started
        }
        host = fixtureHost
        relay = fixtureRelay
        compose.setContent {
            val view = LocalView.current
            SideEffect { rootView = view }
            if (onImeBottom != null) {
                val bottom = WindowInsets.ime.getBottom(LocalDensity.current)
                SideEffect { onImeBottom(bottom) }
            }
            CompositionLocalProvider(LocalChatRecompositionObserver provides observer) {
                RiverPilotTheme { currentModel.value?.let { RootScreen(it) } }
            }
        }
        val startedModel = checkNotNull(model)
        settled {
            startedModel.store.host(fixtureHost.id)?.let { it.snapshot != null && !it.syncing } ==
                true
        }
        return fixtureHost to startedModel
    }

    private fun openThread(
        fixtureHost: MobileFixtureHost,
        appModel: AppModel,
        threadId: String,
    ): ThreadKey {
        val key = ThreadKey(fixtureHost.id, threadId)
        compose.runOnIdle { appModel.open(key) }
        settled { appModel.store.transcript(key).loaded && appModel.messageDraft(key).ready }
        return key
    }

    private fun seedMixedTranscript(
        fixtureHost: MobileFixtureHost,
        threadId: String,
    ): Pair<List<String>, List<String>> {
        val priorMessageIds = listOf("perf-u1", "perf-a1", "perf-u2", "perf-a2")
        val workFirstIds = listOf("perf-t1", "perf-t3")
        val workEntryIds = workFirstIds.map { "work-$it" }

        fixtureHost.publishToolHeader(
            Item(
                id = "perf-u1",
                threadId = threadId,
                seq = 100,
                at = "2026-12-17T10:00:00Z",
                kind = ItemKind.User,
                state = ItemState.Complete,
                text = "Check the build.",
            )
        )
        fixtureHost.publishToolHeader(
            Item(
                id = "perf-t1",
                threadId = threadId,
                seq = 101,
                at = "2026-12-17T10:00:01Z",
                doneAt = "2026-12-17T10:00:04Z",
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool =
                    ToolCall(
                        name = "read_file",
                        arguments = buildJsonObject { put("path", "src/Main.kt") },
                    ),
            )
        )
        fixtureHost.publishToolHeader(
            Item(
                id = "perf-t2",
                threadId = threadId,
                seq = 102,
                at = "2026-12-17T10:00:05Z",
                doneAt = "2026-12-17T10:00:07Z",
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool =
                    ToolCall(
                        name = "bash",
                        arguments = buildJsonObject { put("command", "./gradlew test") },
                    ),
            )
        )
        fixtureHost.publishToolHeader(
            Item(
                id = "perf-a1",
                threadId = threadId,
                seq = 103,
                at = "2026-12-17T10:00:08Z",
                kind = ItemKind.Assistant,
                display = "reply",
                state = ItemState.Complete,
                text = "First turn finished cleanly.",
            )
        )
        fixtureHost.publishToolHeader(
            Item(
                id = "perf-u2",
                threadId = threadId,
                seq = 104,
                at = "2026-12-17T10:01:00Z",
                kind = ItemKind.User,
                state = ItemState.Complete,
                text = "Now inspect the second module.",
            )
        )
        fixtureHost.publishToolHeader(
            Item(
                id = "perf-t3",
                threadId = threadId,
                seq = 105,
                at = "2026-12-17T10:01:01Z",
                doneAt = "2026-12-17T10:01:05Z",
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool =
                    ToolCall(
                        name = "search",
                        arguments = buildJsonObject { put("query", "Conversation") },
                    ),
            )
        )
        fixtureHost.publishToolHeader(
            Item(
                id = "perf-a2",
                threadId = threadId,
                seq = 106,
                at = "2026-12-17T10:01:06Z",
                kind = ItemKind.Assistant,
                display = "reply",
                state = ItemState.Complete,
                text = "Found the module.",
            )
        )
        fixtureHost.publishToolHeader(
            Item(
                id = "perf-stream",
                threadId = threadId,
                seq = 107,
                at = "2026-12-17T10:01:10Z",
                kind = ItemKind.Assistant,
                display = "reply",
                state = ItemState.Running,
                text = "Streaming start",
            )
        )
        return priorMessageIds to workEntryIds
    }

    private fun dispatchImeBottom(heightPx: Int) {
        val view = checkNotNull(rootView) { "Root view not captured" }
        compose.runOnUiThread {
            val insets =
                WindowInsetsCompat.Builder()
                    .setInsets(WindowInsetsCompat.Type.ime(), Insets.of(0, 0, 0, heightPx))
                    .setVisible(WindowInsetsCompat.Type.ime(), heightPx > 0)
                    .build()
            ViewCompat.dispatchApplyWindowInsets(view.rootView, insets)
            ViewCompat.dispatchApplyWindowInsets(view, insets)
        }
        compose.waitForIdle()
    }

    @After
    fun tearDown() {
        runBlocking {
            model?.close()
            relay?.close()
        }
        model = null
        relay = null
        host = null
        rootView = null
        ShadowLooper.idleMainLooper()
        clearPictureCache()
    }

    @Test
    fun keyboardCondensesTheQuestionUntilBackOrOptionsWithoutChangingTheAnswer() {
        val (fixture, app) = startApp(RecordingObserver())
        openThread(fixture, app, fixture.waitingThread)
        val field = compose.onNodeWithTag("composer")
        val answer = compose.onNodeWithTag("answer")
        field.performTextInput("Details")
        dispatchImeBottom(300)
        answer.assertDoesNotExist()
        val options = compose.onNodeWithTag("answer-options").assertIsDisplayed()
        dispatchImeBottom(0)
        answer.assertIsDisplayed()
        field.performClick()
        dispatchImeBottom(300)
        options.performClick()
        answer.assertIsDisplayed()
        field.assertTextContains("Details")
        assertTrue(fixture.sends.isEmpty() && fixture.answers.isEmpty())
    }

    @Test
    fun streamingDeltasDoNotRecomposePriorMessagesOrFinishedWorkLines() =
        checkStreaming(expandWork = false)

    @Test
    fun streamingLeavesAnExpandedWorkGroupAlone() = checkStreaming(expandWork = true)

    private fun checkStreaming(expandWork: Boolean) {
        val observer = RecordingObserver()
        val (fixtureHost, appModel) = startApp(observer)
        val key = openThread(fixtureHost, appModel, fixtureHost.runningThread)
        val (priorMessageIds, workEntryIds) = seedMixedTranscript(fixtureHost, key.thread)

        settled {
            compose.onAllNodesWithTag("assistant-perf-stream").fetchSemanticsNodes().isNotEmpty() &&
                workEntryIds.all {
                    observer.works[it]?.get()?.let { count -> count > 0 } == true
                } &&
                priorMessageIds.any {
                    observer.messages[it]?.get()?.let { count -> count > 0 } == true
                }
        }
        val visiblePriorMessages =
            priorMessageIds.filter { (observer.messages[it]?.get() ?: 0) > 0 }
        val visibleWorkLines = workEntryIds.filter { (observer.works[it]?.get() ?: 0) > 0 }
        assertTrue("Expected at least one visible prior message", visiblePriorMessages.isNotEmpty())
        assertTrue(
            "Expected at least one visible finished work line",
            visibleWorkLines.isNotEmpty(),
        )
        compose.onNodeWithTag("assistant-perf-a2").assertIsDisplayed()
        compose.onNodeWithTag("work-perf-t3").assertIsDisplayed()

        if (expandWork) {
            compose.onNodeWithTag("work-perf-t3").performClick()
            compose.onNodeWithTag("inline-tool-perf-t3").assertIsDisplayed()
        }
        observer.reset()

        val buffer = StringBuilder("Streaming start")
        repeat(30) { step ->
            buffer.append(" token").append(step)
            val expectedText = buffer.toString()
            fixtureHost.publishToolHeader(
                Item(
                    id = "perf-stream",
                    threadId = key.thread,
                    seq = 107,
                    at = "2026-12-17T10:01:10Z",
                    kind = ItemKind.Assistant,
                    display = "reply",
                    state = ItemState.Running,
                    text = expectedText,
                )
            )
            settled {
                appModel.store.transcript(key).items.lastOrNull { it.id == "perf-stream" }?.text ==
                    expectedText
            }
            compose.waitForIdle()
        }

        compose.onNodeWithTag("assistant-perf-a2").assertIsDisplayed()
        compose.onNodeWithTag("work-perf-t3").assertIsDisplayed()
        if (expandWork) compose.onNodeWithTag("inline-tool-perf-t3").assertIsDisplayed()
        val priorMessageRecompositions =
            visiblePriorMessages.sumOf { observer.messages[it]?.get() ?: 0 }
        val finishedWorkRecompositions = visibleWorkLines.sumOf { observer.works[it]?.get() ?: 0 }
        val streamRecompositions = observer.messages["perf-stream"]?.get() ?: 0
        assertTrue("Tail streaming message should recompose", streamRecompositions >= 30)
        assertEquals(0, observer.messages["perf-a2"]?.get() ?: 0)
        assertEquals(0, observer.works["work-perf-t3"]?.get() ?: 0)
        assertEquals(
            "Prior MessageView rows must not recompose during streaming",
            0,
            priorMessageRecompositions,
        )
        assertEquals(
            "Finished WorkLine rows must not recompose during streaming",
            0,
            finishedWorkRecompositions,
        )
    }

    @Test
    fun typingInComposerDoesNotRecomposeTranscriptRows() {
        val observer = RecordingObserver()
        val (fixtureHost, appModel) = startApp(observer)
        val key = openThread(fixtureHost, appModel, fixtureHost.runningThread)
        seedMixedTranscript(fixtureHost, key.thread)

        settled {
            compose.onAllNodesWithTag("assistant-perf-stream").fetchSemanticsNodes().isNotEmpty()
        }
        compose.waitForIdle()
        compose.onNodeWithTag("assistant-perf-a2").assertIsDisplayed()
        compose.onNodeWithTag("work-perf-t3").assertIsDisplayed()
        observer.reset()

        val composer = compose.onNodeWithTag("composer")
        val typed = "abcdefghij"
        typed.forEachIndexed { index, ch ->
            composer.performTextInput(ch.toString())
            val expected = typed.substring(0, index + 1)
            settled { appModel.messageDraft(key).text == expected }
            compose.waitForIdle()
        }

        compose.onNodeWithTag("assistant-perf-a2").assertIsDisplayed()
        compose.onNodeWithTag("work-perf-t3").assertIsDisplayed()
        val viewportRecompositions = observer.viewport.get()
        val messageRecompositions = observer.messages.values.sumOf { it.get() }
        val workRecompositions = observer.works.values.sumOf { it.get() }
        val composerRecompositions = observer.composer.get()
        compose.onNodeWithTag("send").assertIsEnabled()
        assertEquals(typed, appModel.messageDraft(key).text)
        assertTrue("Composer should recompose while typing", composerRecompositions >= typed.length)
        assertEquals(
            "TranscriptViewport must not recompose while typing in composer",
            0,
            viewportRecompositions,
        )
        assertEquals(
            "LazyColumn MessageView rows must not recompose while typing",
            0,
            messageRecompositions,
        )
        assertEquals(
            "LazyColumn WorkLine rows must not recompose while typing",
            0,
            workRecompositions,
        )
    }

    @Test
    fun hostEventsWhileThreadOpenDoNotRecomputeRootFleet() {
        val observer = RecordingObserver()
        val (fixtureHost, appModel) = startApp(observer)
        openThread(fixtureHost, appModel, fixtureHost.runningThread)
        compose.waitForIdle()
        observer.reset()

        repeat(20) { index ->
            val nextStatus = if (index % 2 == 0) ThreadStatus.Running else ThreadStatus.Idle
            fixtureHost.publishStatus(fixtureHost.waitingThread, nextStatus)
            settled {
                appModel.store.host(fixtureHost.id)?.thread(fixtureHost.waitingThread)?.status ==
                    nextStatus
            }
            compose.waitForIdle()
        }

        val fleetWhileOpen = observer.rootFleet.get()
        assertEquals(
            "ThreadTriage.fleet() must not run while ThreadScreen is open",
            0,
            fleetWhileOpen,
        )

        compose.runOnIdle { appModel.back() }
        settled { observer.rootFleet.get() > 0 }
        compose.onNodeWithTag("thread-${fixtureHost.runningThread}").assertIsDisplayed()
    }

    @Test
    fun intermediateImeHeightChangesCauseZeroExtraComposerRecompositions() {
        val observer = RecordingObserver()
        val observedHeights = mutableListOf<Int>()
        compose.setContent {
            val view = LocalView.current
            SideEffect { rootView = view }
            val density = LocalDensity.current
            val bottom = WindowInsets.ime.getBottom(density)
            SideEffect { if (observedHeights.lastOrNull() != bottom) observedHeights.add(bottom) }
            CompositionLocalProvider(LocalChatRecompositionObserver provides observer) {
                RiverPilotTheme {
                    Box {
                        ConversationComposer(
                            text = "",
                            onChange = {},
                            writtenAnswer = false,
                            editable = true,
                            canSend = false,
                            onSend = {},
                            stop = null,
                            canStop = false,
                            onStop = {},
                        )
                    }
                }
            }
        }
        compose.waitForIdle()

        // Transition IME from 0 -> 10px (false -> true)
        dispatchImeBottom(10)
        assertTrue(
            "Expected IME height 10 to propagate, saw $observedHeights",
            10 in observedHeights,
        )
        observer.reset()

        // Intermediate IME animation frames while imeVisible remains true
        for (height in listOf(100, 200, 300)) {
            dispatchImeBottom(height)
            assertTrue(
                "Expected IME height $height to propagate, saw $observedHeights",
                height in observedHeights,
            )
        }
        val composerExtraRecompositions = observer.composer.get()
        assertEquals(
            "Intermediate IME height frames while visible must cause 0 extra ConversationComposer recompositions",
            0,
            composerExtraRecompositions,
        )

        // Closing the keyboard (true -> false) still triggers the visibility transition once.
        dispatchImeBottom(0)
        assertEquals(1, observer.composer.get())
    }

    @Test
    fun intermediateImeHeightChangesCauseZeroExtraRootTabsRecompositions() {
        val observer = RecordingObserver()
        val observedHeights = mutableListOf<Int>()
        startApp(observer) { bottom ->
            if (observedHeights.lastOrNull() != bottom) observedHeights.add(bottom)
        }
        compose.waitForIdle()
        compose.onNodeWithTag("new-message").assertIsDisplayed()

        // Transition IME from 0 -> 10px (false -> true) hides FloatingDock once.
        dispatchImeBottom(10)
        assertTrue(
            "Expected IME height 10 to propagate, saw $observedHeights",
            10 in observedHeights,
        )
        assertTrue(compose.onAllNodesWithTag("new-message").fetchSemanticsNodes().isEmpty())
        observer.reset()

        // Intermediate IME animation frames while keyboard remains visible
        for (height in listOf(100, 200, 300)) {
            dispatchImeBottom(height)
            assertTrue(
                "Expected IME height $height to propagate, saw $observedHeights",
                height in observedHeights,
            )
        }
        val rootShellExtraRecompositions = observer.rootTabsShell.get()
        val rootContentExtraRecompositions = observer.rootTabsContent.get()
        assertEquals(
            "Intermediate IME height frames while visible must cause 0 extra RootTabsShell recompositions",
            0,
            rootShellExtraRecompositions,
        )
        assertEquals(
            "Intermediate IME height frames while visible must cause 0 extra RootTabsShell content recompositions",
            0,
            rootContentExtraRecompositions,
        )

        // Closing the keyboard (true -> false) restores FloatingDock cleanly.
        dispatchImeBottom(0)
        compose.onNodeWithTag("new-message").assertIsDisplayed()
        assertEquals(0, observer.rootTabsShell.get())
        assertEquals(1, observer.rootTabsContent.get())
    }

    @Test
    fun transcriptDerivedCacheRecomputesWorkDurationWhenBackgroundAssistantDoneAtArrives() {
        val cache = TranscriptDerivedCache()
        val background =
            Item(
                id = "bg-1",
                threadId = "th",
                seq = 1,
                at = "2026-12-17T10:00:00Z",
                kind = ItemKind.Assistant,
                display = "background",
                state = ItemState.Complete,
                text = "background note",
            )
        val initialItems = listOf(background)
        val initialEntries = TranscriptEntry.blocks(initialItems)
        cache.updateDocked("th", emptyList(), initialItems)
        cache.updateDerived(
            transcriptItems = initialItems,
            entries = initialEntries,
            dockedIds = emptySet(),
            queuedIds = emptySet(),
            turnUnfinished = false,
        )
        val workId = initialEntries.filterIsInstance<TranscriptEntry.Work>().single().id
        assertEquals("1s", cache.workActivities[workId]?.duration)

        val updatedItems = listOf(background.copy(doneAt = "2026-12-17T10:00:09Z"))
        val updatedEntries = TranscriptEntry.blocks(updatedItems)
        cache.updateDocked("th", emptyList(), updatedItems)
        cache.updateDerived(
            transcriptItems = updatedItems,
            entries = updatedEntries,
            dockedIds = emptySet(),
            queuedIds = emptySet(),
            turnUnfinished = false,
        )
        assertEquals("9s", cache.workActivities[workId]?.duration)
    }

    @Test
    fun workActivityCacheReusesUnchangedGroupsAcrossStreamingPrependsAndUpdates() {
        val cache = WorkActivityCache()
        val t1 =
            Item(
                id = "t1",
                threadId = "th",
                seq = 1,
                at = "2026-12-17T10:00:00Z",
                doneAt = "2026-12-17T10:00:03Z",
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool = ToolCall("read_file", buildJsonObject { put("path", "A.kt") }),
            )
        val t2 =
            Item(
                id = "t2",
                threadId = "th",
                seq = 2,
                at = "2026-12-17T10:00:04Z",
                kind = ItemKind.Tool,
                state = ItemState.Running,
                text = "",
                tool = ToolCall("bash", buildJsonObject { put("command", "ls") }),
            )
        val reply1 =
            Item(
                id = "a1",
                threadId = "th",
                seq = 3,
                kind = ItemKind.Assistant,
                display = "reply",
                state = ItemState.Running,
                text = "hello",
            )
        val work1 = TranscriptEntry.Work(first = "t1", itemIds = listOf("t1"), running = false)
        val work2 = TranscriptEntry.Work(first = "t2", itemIds = listOf("t2"), running = true)

        val initial =
            cache.resolve(
                listOf(work1, work2, TranscriptEntry.Message(reply1)),
                listOf(t1, t2, reply1),
            )
        val firstWork1 = checkNotNull(initial[work1.id])
        val firstWork2 = checkNotNull(initial[work2.id])

        // Streaming delta on tail assistant message: exact same WorkActivity references.
        val reply2 = reply1.copy(text = "hello world")
        val afterDelta =
            cache.resolve(
                listOf(work1, work2, TranscriptEntry.Message(reply2)),
                listOf(t1, t2, reply2),
            )
        assertSame(firstWork1, afterDelta[work1.id])
        assertSame(firstWork2, afterDelta[work2.id])

        // Prepending an earlier message shifts all indices: unchanged work groups still reuse
        // instances.
        val earlier =
            Item(
                id = "u0",
                threadId = "th",
                seq = 0,
                kind = ItemKind.User,
                state = ItemState.Complete,
                text = "earlier",
            )
        val afterPrepend =
            cache.resolve(
                listOf(
                    TranscriptEntry.Message(earlier),
                    work1,
                    work2,
                    TranscriptEntry.Message(reply2),
                ),
                listOf(earlier, t1, t2, reply2),
            )
        assertSame(firstWork1, afterPrepend[work1.id])
        assertSame(firstWork2, afterPrepend[work2.id])

        // Updating only work2's tool item replaces work2's WorkActivity while keeping work1
        // identical.
        val t2Done = t2.copy(state = ItemState.Complete, doneAt = "2026-12-17T10:00:08Z")
        val work2Done = work2.copy(running = false)
        val afterToolDone =
            cache.resolve(
                listOf(
                    TranscriptEntry.Message(earlier),
                    work1,
                    work2Done,
                    TranscriptEntry.Message(reply2),
                ),
                listOf(earlier, t1, t2Done, reply2),
            )
        assertSame(firstWork1, afterToolDone[work1.id])
        assertNotSame(firstWork2, afterToolDone[work2Done.id])
    }
}
