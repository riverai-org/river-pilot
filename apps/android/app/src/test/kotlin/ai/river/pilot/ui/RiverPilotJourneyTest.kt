package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.PairingPreferences
import ai.river.pilot.R
import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.NeedPR
import ai.river.pilot.kit.NeedsList
import ai.river.pilot.kit.RuntimeEvent
import ai.river.pilot.kit.SnapshotReducer
import ai.river.pilot.kit.decode
import ai.river.pilot.kit.toJson
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.RelayClient
import ai.river.pilot.kit.WebSocketConnection
import android.app.Application
import android.view.View
import android.graphics.Bitmap
import androidx.activity.ComponentDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.click
import androidx.compose.ui.test.isRoot
import androidx.compose.ui.test.onLast
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.swipeUp
import java.io.File
import java.util.concurrent.LinkedBlockingQueue
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowDialog
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class RiverPilotJourneyTest {
    @get:Rule val compose = createComposeRule()
    private lateinit var host: MobileFixtureHost
    private val fontScale = mutableFloatStateOf(1f)
    private var surfaceLuminance = 1f
    private lateinit var relay: RelayClient
    private lateinit var model: AppModel

    private fun connect(newThreads: Boolean = true, followUpQuestion: String? = null, owner: LifecycleOwner? = null, commands: Boolean = false) {
        host = MobileFixtureHost(newThreads, followUpQuestion, commands)
        val url = "wss://127.0.0.1/client"
        relay = RelayClient(url, { host }, Dispatchers.Default.limitedParallelism(1))
        // Paired with the fixture's Mac, so the app shows its threads rather than the pairing screen.
        PairingPreferences(RuntimeEnvironment.getApplication())
            .save(DirectPairing(url, ByteArray(32), host.id, "Fixture Mac", "phone"))
        compose.runOnUiThread {
            model = AppModel(RuntimeEnvironment.getApplication(), relay)
            model.store.start()
        }
        compose.setContent {
            val density = LocalDensity.current.density
            CompositionLocalProvider(
                LocalDensity provides Density(density, fontScale.floatValue),
                LocalLifecycleOwner provides (owner ?: LocalLifecycleOwner.current),
            ) {
                RiverPilotTheme {
                    val surface = MaterialTheme.colorScheme.surface
                    SideEffect { surfaceLuminance = surface.luminance() }
                    RootScreen(model)
                }
            }
        }
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.hosts.value.any { it.snapshot != null && !it.syncing }
        }
    }

    @Test
    fun savedComposerSurvivesAnOutboxWriteFailureAndRetriesOnceAfterRecreation() {
        connect(commands = true)
        val url = relay.url
        val app = RuntimeEnvironment.getApplication() as Application
        val key = ThreadKey(host.id, host.runningThread)
        compose.runOnIdle { model.open(key) }
        val field = compose.onNodeWithTag("composer")
        val prompt = "keep this draft until it is on disk"
        field.performTextReplacement(prompt)
        val request = model.messageDraft(key).requestId
        compose.runOnIdle { model.showSettings = true }
        compose.waitUntil(10_000) { File(app.noBackupFilesDir, "river-pilot-drafts").walkTopDown().any { it.isFile && !it.name.endsWith(".tmp") } }
        compose.runOnIdle { model.showSettings = false }
        field.assertTextContains(prompt)
        val folder = File(File(app.noBackupFilesDir, "river-pilot-mobile"), java.util.UUID.nameUUIDFromBytes(url.toByteArray()).toString())
        folder.mkdirs()
        val blocked = File(folder, "outbox.json.tmp")
        assertTrue(blocked.mkdir())
        compose.onNodeWithTag("send-after-turn").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.error.value != null && model.store.pending.value[key].isNullOrEmpty()
        }
        field.assertTextContains(prompt)
        assertTrue(host.sends.isEmpty())
        val savedNavigation = model.saveNavigation()
        runBlocking { relay.close() }
        host = MobileFixtureHost(true, null, commands = true)
        relay = RelayClient(url, { host }, Dispatchers.Default.limitedParallelism(1))
        compose.runOnUiThread {
            model = AppModel(app, relay)
            model.restoreNavigation(savedNavigation)
            model.store.start()
            fontScale.floatValue = 1.05f
        }
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.host(key.host)?.hasCurrentSnapshot == true && model.messageDraft(key).ready
        }
        field.assertTextContains(prompt)
        assertEquals(request, model.messageDraft(key).requestId)
        assertTrue(blocked.delete())
        compose.onNodeWithTag("send-after-turn").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            host.sends.size == 1 && model.messageDraft(key).text.isEmpty() && model.store.pending.value[key].isNullOrEmpty()
        }
        val action = host.sends.single().getValue("args").jsonObject.getValue("action").jsonObject
        assertEquals(request, action.getValue("request").jsonPrimitive.content)
    }

    /**
     * Opens the new-message sheet, types `text`, closes it by `dismiss`, and opens it again once
     * the draft is saved and its editor let go, so the draft reopens from the phone's storage.
     */
    private fun dismissedNewMessage(text: String, dismiss: () -> Unit): String {
        val field = compose.onNodeWithTag("new-message-text")
        compose.onNodeWithTag("new-message").performClick()
        field.performTextInput(text)
        settled { model.messageDraft(null).text == text }
        val editor = model.messageDraft(null)
        dismiss()
        waitFor("new-message-text", present = false)
        settled { !editor.retainingText }
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        assertNotSame(editor, model.messageDraft(null))
        return model.messageDraft(null).text
    }

    private fun backOnTheSheet() =
        compose.runOnIdle {
            (ShadowDialog.getLatestDialog() as ComponentDialog).onBackPressedDispatcher.onBackPressed()
        }

    @Test
    fun aStartWhoseAnswerWasLostIsRepeatedWhenItsKeptDraftIsSentAgain() {
        connect()
        host.loseNextCreation = true
        val app = RuntimeEnvironment.getApplication() as Application
        val prompt = "Start this thread once"
        compose.onNodeWithTag("new-message").performClick()
        compose.onNodeWithTag("new-message-text").performTextInput(prompt)
        compose.onNodeWithTag("new-message-send").performClick()
        // The computer took the start, but its answer did not arrive.
        settled { host.creations.size == 1 }
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodesWithText(app.getString(R.string.conversation_start_unconfirmed)).fetchSemanticsNodes().isNotEmpty()
        }
        // Closed and opened again, the sheet keeps the draft, and sending it repeats the start.
        backOnTheSheet()
        waitFor("new-message-text", present = false)
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready && model.messageDraft(null).text == prompt }
        compose.onNodeWithTag("new-message-send").performClick()
        settled { host.creations.size == 2 && model.route != null }
        val (first, again) = host.creations.map { it.getValue("args").jsonObject }
        assertEquals(text(first, "id"), text(again, "id"))
        assertEquals(text(first, "request"), text(again, "request"))
        assertEquals(1, host.creations.map { text(it.getValue("args").jsonObject, "id") }.toSet().size)
    }

    private fun newMessageDraftFile() =
        File((RuntimeEnvironment.getApplication() as Application).noBackupFilesDir, "river-pilot-drafts")
            .walk()
            .singleOrNull { it.name == "new-message" }

    @Test
    fun backClosesTheNewMessageSheetAndKeepsItsDraft() {
        connect()
        val text = "Kept after Back"
        val reopened = dismissedNewMessage(text) { backOnTheSheet() }
        assertEquals(text, reopened)
        compose.onNodeWithTag("new-message-text").assertTextContains(text)
        assertTrue(newMessageDraftFile() != null)
    }

    @Test
    fun aSwipeDownClosesTheNewMessageSheetAndKeepsItsDraft() {
        connect()
        val text = "Kept after a swipe"
        val reopened = dismissedNewMessage(text) {
            compose.onAllNodes(isRoot()).onLast().performTouchInput { swipeDown() }
        }
        assertEquals(text, reopened)
        compose.onNodeWithTag("new-message-text").assertTextContains(text)
        assertTrue(newMessageDraftFile() != null)
    }

    @Test
    fun aTapOutsideClosesTheNewMessageSheetAndKeepsItsDraft() {
        connect()
        val text = "Kept after a tap outside"
        val reopened = dismissedNewMessage(text) {
            // The scrim above the sheet: the sheet's dialog window, at its top edge.
            compose.onAllNodes(isRoot()).onLast().performTouchInput { click(Offset(centerX, 1f)) }
        }
        assertEquals(text, reopened)
        compose.onNodeWithTag("new-message-text").assertTextContains(text)
        assertTrue(newMessageDraftFile() != null)
    }

    @Test
    fun cancelClosesTheNewMessageSheetAndDiscardsItsDraft() {
        connect()
        val app = RuntimeEnvironment.getApplication() as Application
        val reopened = dismissedNewMessage("Discarded by Cancel") {
            compose.onNodeWithText(app.getString(R.string.common_cancel)).performClick()
        }
        assertEquals("", reopened)
        settled { newMessageDraftFile() == null }
    }

    @Test
    fun anUnreadableNewMessageDraftCanBeRetriedOrDiscardedAfterRestart() {
        connect()
        val app = RuntimeEnvironment.getApplication() as Application
        val original = "Keep the message I was writing"
        val replacement = "Create a new task after recovery"
        val field = compose.onNodeWithTag("new-message-text")
        val send = compose.onNodeWithTag("new-message-send")
        val retry = compose.onNodeWithText(app.getString(R.string.draft_retry))
        compose.onNodeWithTag("new-message").performClick()
        field.performTextInput(original)
        val first = model.messageDraft(null)
        val request = first.requestId
        restartInSettings(MobileFixtureHost(true, null))
        settled { !first.retainingText }
        val record = File(app.noBackupFilesDir, "river-pilot-drafts").walk().single { it.name == "new-message" }
        val valid = record.readBytes()
        val damaged = byteArrayOf(0x7f)

        fun reopenDamagedSheet() {
            record.writeBytes(damaged)
            compose.runOnIdle { model.showSettings = false }
            settled { model.messageDraft(null).canDiscardUnreadable }
            field.assertIsNotEnabled()
            send.assertIsNotEnabled()
        }

        reopenDamagedSheet()
        retry.performClick()
        settled { model.messageDraft(null).canDiscardUnreadable }
        assertArrayEquals(damaged, record.readBytes())
        record.writeBytes(valid)
        retry.performClick()
        settled { model.messageDraft(null).ready }
        field.assertIsEnabled().assertTextContains(original)
        assertEquals(request, model.messageDraft(null).requestId)
        assertArrayEquals(valid, record.readBytes())

        compose.runOnIdle { model.showSettings = true }
        waitFor("new-message-text", present = false)
        reopenDamagedSheet()
        compose.onNodeWithTag("discard-unreadable-draft").assertIsDisplayed().performClick()
        settled { model.messageDraft(null).ready && !record.exists() }
        assertEquals("", model.messageDraft(null).text)
        field.assertIsEnabled().performTextInput(replacement)
        send.assertIsEnabled().performClick()
        settled { host.creations.size == 1 && model.route != null }
        val created = host.creations.single().getValue("args").jsonObject
        assertEquals(replacement, text(created, "prompt"))
    }

    @Test
    fun existingRecipientSheetStaysOpenUntilTheOutboxAcceptsThePrompt() {
        connect(newThreads = false, commands = true)
        val directory = File(RuntimeEnvironment.getApplication().noBackupFilesDir, "river-pilot-mobile")
        val relayDirectory = File(directory, java.util.UUID.nameUUIDFromBytes(relay.url.toByteArray()).toString())
        relayDirectory.mkdirs()
        val blocked = File(relayDirectory, "outbox.json.tmp")
        assertTrue(blocked.mkdir())
        val prompt = "save this message before closing the sheet"
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("new-message").performClick()
        compose.onNodeWithText(host.waitingTitle).performScrollTo().performClick()
        val field = compose.onNodeWithTag("new-message-text")
        field.performTextInput(prompt)
        compose.onNodeWithTag("new-message-send").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.error.value != null && model.store.pending.value.isEmpty()
        }
        field.assertTextContains(prompt)
        assertEquals(null, model.route)
        assertTrue(host.sends.isEmpty())
        assertTrue(blocked.delete())
        compose.onNodeWithTag("new-message-send").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            host.sends.size == 1 && model.route == ThreadKey(host.id, host.waitingThread)
        }
        assertEquals(prompt, host.sends.single().getValue("args").jsonObject.getValue("action").jsonObject.getValue("prompt").jsonPrimitive.content)
    }

    @Test
    fun dashboardPausesInBackgroundAndRefreshesOnReturn() {
        val owner = object : LifecycleOwner {
            override val lifecycle = LifecycleRegistry(this)
        }
        compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.CREATED }
        connect(owner = owner)
        compose.mainClock.advanceTimeBy(2_000)
        assertTrue(model.dashboard.snapshots.value.isEmpty())

        fun resumeAndWaitForTitle() {
            compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.STARTED }
            compose.waitUntil(10_000) {
                ShadowLooper.idleMainLooper()
                model.dashboard.snapshots.value[host.id]?.prs?.firstOrNull()?.title == host.prTitle
            }
        }
        resumeAndWaitForTitle()
        val original = host.prTitle
        compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.CREATED }
        val revision = model.store.dashboardRevision.value
        host.changePullRequestTitle("Updated on the desktop")
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.dashboardRevision.value != revision
        }
        compose.mainClock.advanceTimeBy(2_000)
        assertEquals(original, model.dashboard.snapshots.value[host.id]?.prs?.firstOrNull()?.title)
        resumeAndWaitForTitle()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun settingsSwitchesSidebarAndAppearanceAndReturnsFromAdvanced() {
        connect()
        compose.onNodeWithTag("settings").performClick()
        host.publishMacs(includeSecond = true)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.hosts.value.size == 2 && model.store.hosts.value.all { it.snapshot != null }
        }
        val primary = compose.onNodeWithText("Ada's MacBook Pro")
        val second = compose.onNodeWithText("Mac mini")
        primary.assertIsSelected()
        second.assertIsNotSelected()
        compose.onNodeWithTag("forget-computer-${host.id}").assertExists()
        assertTrue(compose.onNodeWithTag("add-computer").getBoundsInRoot().top >= second.getBoundsInRoot().bottom)
        val preview = File(File("build/reports/settings").apply { mkdirs() }, "settings-android.png")
        preview.outputStream().use { compose.onRoot().captureToImage().asAndroidBitmap().compress(Bitmap.CompressFormat.PNG, 100, it) }
        second.performClick().assertIsSelected()
        primary.assertIsNotSelected()
        compose.onNodeWithText("Automatic").performScrollTo().performClick()
        compose.onNodeWithText("Dark").performClick()
        compose.onNodeWithText("Dark").assertHasClickAction()
        compose.onNodeWithText("Advanced").performScrollTo().performClick()
        compose.onNodeWithText("Saved conversations").assertIsDisplayed()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithText("Done").performClick()
        compose.onNodeWithTag("settings").assertTextContains("Mac mini").performClick()
        second.assertIsSelected()
        compose.onNodeWithText("Dark").assertHasClickAction()
        host.publishMacs(includeSecond = false)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.hosts.value.any { it.name == "Mac mini" && !it.online }
        }
        second.assertIsSelected().assertTextContains("Last seen", substring = true)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun threadHeaderAndRecoveryFollowTheHostAtLargeType() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        compose.runOnIdle {
            fontScale.floatValue = 2f
            model.open(key)
        }
        val header = compose.onNodeWithTag("thread-heading")
        val recovery = compose.onNodeWithTag("thread-recovery")
        fun status(value: ThreadStatus) {
            host.publishStatus(key.thread, value)
            compose.waitUntil(10_000) {
                ShadowLooper.idleMainLooper()
                model.store.hosts.value.firstOrNull { it.id == key.host }?.thread(key.thread)?.status == value
            }
        }

        header.assertIsDisplayed().assertTextContains("Working · River Pilot")
        val requiredHeight = with(Density(compose.density.density, 2f)) { 22.sp.toPx() + 16.sp.toPx() }
        assertTrue("The toolbar must show both scaled lines", header.fetchSemanticsNode().boundsInRoot.height + 2f >= requiredHeight)
        recovery.assertDoesNotExist()
        status(ThreadStatus.Failed)
        header.assertTextContains("Stopped · River Pilot")
        recovery.assertIsDisplayed().assertTextContains("This thread stopped before it finished")
            .assertTextContains("Send a message to pick up where it left off.")
        status(ThreadStatus.Disconnected)
        header.assertTextContains("Disconnected · River Pilot")
        recovery.assertIsDisplayed().assertTextContains("This thread lost its connection")
        status(ThreadStatus.Killed)
        header.assertTextContains("Stopped · River Pilot")
        recovery.assertDoesNotExist()
    }

    private fun open(thread: String): ThreadKey {
        val key = ThreadKey(host.id, thread)
        compose.runOnIdle { model.open(key) }
        settled { model.store.transcript(key).loaded }
        return key
    }

    /** Waits for `condition`, flushing pending recompositions and main-looper work meanwhile. */
    private fun settled(condition: () -> Boolean) {
        compose.waitForIdle()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            condition()
        }
    }

    /**
     * Reloads `key`'s host and waits for that reload itself: its new snapshot, and the transcript
     * loaded again from it with nothing still loading. A wait for what the page says can end on the
     * load opening the thread began, and the reload then lands mid-test: a "Load earlier" tapped
     * while it runs is disabled or meets a transcript of the snapshot before, and reads nothing.
     */
    private fun resynced(key: ThreadKey) {
        val before = model.store.host(key.host)!!.syncGeneration
        compose.runOnUiThread { model.store.resync(key.host) }
        settled {
            val generation = model.store.host(key.host)?.syncGeneration ?: before
            val transcript = model.store.transcript(key)
            generation > before && transcript.generation == generation && transcript.loaded && !transcript.loading
        }
    }

    /** Waits for the action a tap sent, by its name. */
    private fun acted(name: String): JsonObject {
        settled { host.acted(name) != null }
        return checkNotNull(host.acted(name))
    }

    private fun text(action: JsonObject, field: String) = action.getValue(field).jsonPrimitive.content

    private fun waitFor(tag: String, present: Boolean = true) =
        settled { compose.onAllNodesWithTag(tag).fetchSemanticsNodes().isNotEmpty() == present }

    @Test
    fun sendJoinsTheRunningTurnAndCanWaitForItInstead() {
        connect()
        open(host.runningThread)
        compose.onNodeWithTag("send-after-turn").assertDoesNotExist()
        compose.onNodeWithTag("composer").performTextInput("Use the staging key")
        compose.onNodeWithTag("send-after-turn").assertIsDisplayed()
        compose.onNodeWithTag("send").performClick()
        settled { host.sends.size == 1 }
        assertEquals("steer", text(host.actions.first { text(it, "action") == "send" }, "delivery"))

        compose.onNodeWithTag("composer").performTextInput("Then open the PR")
        compose.onNodeWithTag("send-after-turn").performClick()
        settled { host.sends.size == 2 }
        val later = host.actions.last { text(it, "action") == "send" }
        assertEquals("queue" to "Then open the PR", text(later, "delivery") to text(later, "prompt"))
        compose.onNodeWithTag("send-after-turn").assertDoesNotExist()
    }

    @Test
    fun theThreadMenuChangesTheModelAndForceStopAsksHowMuchToEnd() {
        connect()
        val key = open(host.runningThread)
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithTag("thread-model").performClick()
        waitFor("model-gpt-6-astra")
        // A thread with nothing chosen runs the computer's defaults, and Apply waits for a change.
        compose.onNodeWithTag("model-gpt-6-astra").assertIsSelected()
        compose.onNodeWithTag("effort-medium").assertIsSelected()
        compose.onNodeWithTag("model-apply").assertIsNotEnabled()
        compose.onNodeWithTag("model-claude-opus-5").performClick()
        compose.onNodeWithTag("effort-xhigh").performClick()
        compose.onNodeWithTag("window-1000000").performClick()
        compose.onNodeWithTag("model-apply").performClick()
        val chosen = acted("set_model")
        assertEquals(
            listOf(key.thread, "claude-opus-5", "xhigh", "1000000"),
            listOf("id", "model", "effort", "contextWindow").map { text(chosen, it) },
        )
        waitFor("model-sheet", present = false)
        settled { model.store.host(key.host)?.thread(key.thread)?.model == "claude-opus-5" }

        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithTag("force-stop").performClick()
        compose.onNodeWithText("Force stop this thread?").assertIsDisplayed()
        assertNull("nothing ends before the choice", host.acted("kill_thread"))
        compose.onNodeWithTag("kill-thread-and-tools").performClick()
        assertEquals(key.thread, text(acted("kill_thread_and_tools"), "id"))
        assertNull(host.acted("kill_thread"))
    }

    @Test
    fun needsYouSaysWhenAListWasCutForEachOfTwoMacsWithOneName() {
        connect()
        val name = model.store.hosts.value.single().name
        host.needsTotal = 250
        host.secondName = name
        host.publishNeeds(
            listOf(Need(id = "action", kind = "decision", title = "Rotate the staging key", threadId = host.waitingThread, threadTitle = host.waitingTitle, since = "2026-10-19T17:00:00.000Z", version = "v1", declaredKind = "action")),
        )
        host.publishMacs(includeSecond = true)
        settled { model.store.hosts.value.size == 2 && model.store.hosts.value.all { model.store.needs.value[it.id]?.total == 250 } }
        assertEquals(listOf(name, name), model.store.hosts.value.map { it.name })
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("needs-inbox").performClick()
        // Each computer says so for itself; the list tells them apart by ID, not by the name they share.
        compose.onNode(hasScrollToNodeAction()).performScrollToNode(hasText("$name has 250 items; the first 1 are shown."))
        // The notices end the list: bring the last of it into view.
        compose.onNode(hasScrollToNodeAction()).performTouchInput { swipeUp() }
        compose.waitForIdle()
        assertEquals(2, compose.onAllNodesWithTag("needs-cut").fetchSemanticsNodes().size)
    }

    private fun edits() = host.actions.filter { text(it, "action") == "edit_queued" }

    @Test
    fun aQueuedMessageIsEditedOnTheHostThatHoldsIt() {
        connect()
        val key = open(host.runningThread)
        val queued = checkNotNull(model.store.host(key.host)?.snapshot?.queued?.single { it.threadId == key.thread })
        compose.onNodeWithTag("edit-queued-${queued.id}").performScrollTo().performClick()
        compose.onNodeWithTag("queued-editor").assertTextContains(queued.prompt)
        compose.onNodeWithTag("queued-editor").performTextReplacement("Add a settings screen and a test")
        compose.onNodeWithTag("save-queued").performScrollTo().performClick()
        settled { edits().size == 2 }
        val (opened, saved) = edits()
        assertEquals("true" to null, text(opened, "editing") to opened["prompt"])
        assertEquals(listOf(queued.id, "Add a settings screen and a test", "false"), listOf("request", "prompt", "editing").map { text(saved, it) })
        waitFor("queued-editor", present = false)
        // Saved, the message is released already: leaving the thread owes the computer nothing more.
        compose.runOnIdle { model.back() }
        compose.waitForIdle()
        ShadowLooper.idleMainLooper()
        assertEquals(2, edits().size)
    }

    @Test
    fun leavingAnOpenEditorReleasesTheMessageAndKeepsTheText() {
        connect()
        val key = open(host.runningThread)
        val queued = checkNotNull(model.store.host(key.host)?.snapshot?.queued?.single { it.threadId == key.thread })
        compose.onNodeWithTag("edit-queued-${queued.id}").performScrollTo().performClick()
        compose.onNodeWithTag("queued-editor").performTextReplacement("Half a thought")
        settled { edits().size == 1 }
        // The computer must not keep holding a message nobody is editing.
        compose.runOnIdle { model.back() }
        settled { edits().size == 2 }
        val released = edits().last()
        assertEquals(listOf(queued.id, "false"), listOf("request", "editing").map { text(released, it) })
        assertNull("it is released as it was", released["prompt"])

        // Back in the thread the editor still has the text, and holds the message again.
        compose.runOnIdle { model.open(key) }
        waitFor("queued-editor")
        compose.onNodeWithTag("queued-editor").assertTextContains("Half a thought")
        settled { edits().size == 3 }
        assertEquals("true", text(edits().last(), "editing"))
        compose.onNodeWithTag("cancel-queued").performScrollTo().performClick()
        settled { edits().size == 4 }
        assertEquals("false" to null, text(edits().last(), "editing") to edits().last()["prompt"])
        waitFor("queued-editor", present = false)
    }

    @Test
    fun aReleasedQueueEditCanBeRecoveredAfterTheMacDeliversTheMessage() {
        connect()
        val key = open(host.runningThread)
        val message = checkNotNull(model.store.host(key.host)?.snapshot?.queued?.single { it.threadId == key.thread })
        val composerText = "A separate draft for this thread"
        val editedText = "My unfinished changes to the queued message"
        compose.onNodeWithTag("composer").performTextReplacement(composerText)
        compose.onNodeWithTag("edit-queued-${message.id}").performScrollTo().performClick()
        compose.onNodeWithTag("queued-editor").performTextReplacement(editedText)
        val queuedDraft = model.messageDraft(key, message.id)
        compose.runOnIdle { model.back() }
        settled { edits().size == 2 && !queuedDraft.retainingText }
        assertEquals("false", text(edits().last(), "editing"))

        host.deliverQueued(key.thread, message.id)
        settled { model.store.host(key.host)?.snapshot?.queued?.none { it.id == message.id } == true }
        open(key.thread)
        val recovered = "recovered-queued-${message.id}"
        waitFor(recovered)
        compose.onNodeWithTag("composer").assertTextContains(composerText)
        assertTrue(host.sends.isEmpty())

        // A fresh process starts directly in Settings, without opening the previous queue row.
        val app = RuntimeEnvironment.getApplication() as Application
        restartInSettings(MobileFixtureHost(true, null).also { it.deliverQueued(key.thread, message.id) })
        waitFor(recovered)
        compose.onNodeWithTag(recovered).performScrollTo().performClick()
        settled { compose.onAllNodesWithText(editedText).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("copy-recovered-${message.id}").performClick()
        val clipboard = app.getSystemService(android.content.ClipboardManager::class.java)
        assertEquals(editedText, clipboard.primaryClip?.getItemAt(0)?.text?.toString())
        compose.onNodeWithTag(recovered).performScrollTo().performClick()
        settled { compose.onAllNodesWithText(editedText).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("discard-recovered-${message.id}").performClick()
        waitFor(recovered, present = false)
        compose.runOnIdle { model.showSettings = false }
        compose.onNodeWithTag("composer").assertTextContains(composerText)
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun aDeletedConversationDraftCanBeRecoveredInSettingsAfterRestart() {
        connect()
        val key = open(host.runningThread)
        val draft = model.messageDraft(key)
        val text = "The draft I was writing when the thread was deleted"
        val attachment = Attachment("/attachments/review.pdf", "Review notes.pdf", "application/pdf")
        compose.onNodeWithTag("composer").performTextReplacement(text)
        compose.runOnIdle {
            draft.attachments = listOf(attachment)
            model.back()
        }
        settled { !draft.retainingText }
        host.removeThread(key.thread)
        settled { model.store.host(key.host)?.thread(key.thread) == null }

        // After a cold start the computer omits the deleted thread and does not replay its deletion.
        restartInSettings(MobileFixtureHost(true, null).also { it.removeThread(key.thread, announce = false) })
        val recovered = "recovered-thread-${key.thread}"
        waitFor(recovered)
        compose.onNodeWithTag(recovered).performScrollTo().performClick()
        settled { compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithText(attachment.name).assertIsDisplayed()
        compose.onNodeWithTag("copy-recovered-thread-${key.thread}").performClick()
        val app = RuntimeEnvironment.getApplication() as Application
        assertEquals(text, app.getSystemService(android.content.ClipboardManager::class.java).primaryClip?.getItemAt(0)?.text?.toString())
        compose.onNodeWithTag(recovered).performScrollTo().performClick()
        settled { compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("discard-recovered-thread-${key.thread}").performClick()
        waitFor(recovered, present = false)
        assertTrue(host.sends.isEmpty())
    }

    private fun restartInSettings(nextHost: MobileFixtureHost) {
        val url = relay.url
        val app = RuntimeEnvironment.getApplication() as Application
        compose.runOnIdle { model.showSettings = true }
        val navigation = model.saveNavigation()
        runBlocking { relay.close() }
        host = nextHost
        relay = RelayClient(url, { host }, Dispatchers.Default.limitedParallelism(1))
        compose.runOnUiThread {
            model = AppModel(app, relay)
            model.restoreNavigation(navigation)
            model.store.start()
            fontScale.floatValue = 1.05f
        }
        settled { model.store.host(host.id)?.hasCurrentSnapshot == true }
    }

    @Test
    fun aCutOffThreadResumesAndAFailedOneDismissesItsError() {
        connect()
        val key = open(host.runningThread)
        fun status(value: ThreadStatus) {
            host.publishStatus(key.thread, value)
            settled { model.store.host(key.host)?.thread(key.thread)?.status == value }
        }
        status(ThreadStatus.Disconnected)
        compose.onNodeWithTag("dismiss-error").assertDoesNotExist()
        compose.onNodeWithTag("resume-thread").performScrollTo().performClick()
        val resume = acted("resume")
        assertEquals(key.thread, text(resume, "id"))
        assertTrue("each ask is its own request", text(resume, "request").isNotEmpty())

        host.publishError(key.thread, "e1", "The model gateway refused the request", 40)
        status(ThreadStatus.Failed)
        settled { model.store.transcript(key).items.any { it.id == "e1" } }
        compose.onNodeWithTag("resume-thread").assertDoesNotExist()
        compose.onNodeWithTag("dismiss-error").performScrollTo().performClick()
        assertEquals(key.thread to "e1", text(acted("dismiss_error"), "id") to text(acted("dismiss_error"), "item"))
        // The host clears the failure, and the card goes with it.
        waitFor("thread-recovery", present = false)
        val historicalError = compose.onNodeWithTag("error-e1")
        historicalError.performScrollTo().assertIsDisplayed().performTouchInput { longClick() }
        compose.onNodeWithText("Copy the error").performClick()
        val clipboard = RuntimeEnvironment.getApplication().getSystemService(android.content.ClipboardManager::class.java)
        assertEquals("The model gateway refused the request", clipboard.primaryClip?.getItemAt(0)?.text?.toString())
    }

    @Test
    fun anAlertShowsInItsThreadUntilItIsDismissed() {
        connect()
        val alert = checkNotNull(model.store.hosts.value.first().snapshot?.items?.single { it.isOpenAlert })
        val key = open(alert.threadId)
        compose.onNodeWithTag("alert-${alert.id}").performScrollTo().assertIsDisplayed()
        compose.onNodeWithText("Worktree /tmp/x is dirty; left in place").assertIsDisplayed()
        compose.onNodeWithTag("dismiss-alert-${alert.id}").performClick()
        assertEquals(key.thread to alert.id, text(acted("dismiss_alert"), "id") to text(acted("dismiss_alert"), "item"))
        waitFor("alert-${alert.id}", present = false)
        assertNull(model.store.host(key.host)?.snapshot?.alerts?.get(key.thread))
    }

    @Test
    fun toolDisclosureKeepsTheRequestedPageWhileCollapsed() {
        connect()
        val key = open(host.runningThread)
        val item = model.store.host(key.host)!!.snapshot!!.items.single { it.threadId == key.thread && it.isToolInFlight }
        host.publishToolHeader(item.copy(tool = checkNotNull(item.tool).copy(outputBytes = 6L)))
        settled { model.store.transcript(key).items.any { it.id == item.id && it.tool?.outputBytes == 6L } }
        compose.onNodeWithContentDescription("Open work details").performClick()
        compose.onNodeWithTag("composer").assertExists()
        compose.onNodeWithContentDescription("Close work details").assertIsDisplayed()
        val details = compose.onNodeWithTag("work-details")
        val partialTop = details.getBoundsInRoot().top
        compose.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.Expand))
            .performSemanticsAction(SemanticsActions.Expand)
        compose.waitForIdle()
        assertTrue(details.getBoundsInRoot().top < partialTop)
        val summary = compose.onNodeWithTag("tool-disclosure-${item.id}")
        val more = compose.onNodeWithTag("rest-output-${item.id}")
        summary.assertHasClickAction().assertTextContains("Searching Origin")
        more.assertDoesNotExist()
        summary.performClick()
        more.assertIsDisplayed()
        compose.onNodeWithText("query").assertIsDisplayed()
        compose.onNodeWithText("Origin").assertIsDisplayed()
        assertTrue(host.bodyReads.isEmpty())
        more.performClick()
        settled { host.bodyReads.size == 1 }
        summary.performClick()
        host.finishBody("abc", next = 3)
        more.assertDoesNotExist()
        summary.performClick()
        compose.waitUntil(10_000) { compose.onAllNodesWithText("abc").fetchSemanticsNodes().isNotEmpty() }
        more.performClick()
        settled { host.bodyReads.size == 2 }
        assertEquals(listOf("0", "3"), host.bodyReads.map { it.getValue("args").jsonObject.getValue("offset").jsonPrimitive.content })
        host.finishBody("def", next = null)
        compose.waitUntil(10_000) { compose.onAllNodesWithText("abcdef").fetchSemanticsNodes().isNotEmpty() }
        more.assertDoesNotExist()
        summary.performClick()
        compose.onNodeWithText("abcdef").assertDoesNotExist()
        summary.performClick()
        compose.onNodeWithText("abcdef").assertIsDisplayed()
        assertEquals(2, host.bodyReads.size)
        compose.onNodeWithContentDescription("Close work details").performClick()
        compose.onNodeWithTag("work-details").assertDoesNotExist()
        compose.onNodeWithTag("composer").assertIsDisplayed()
    }

    @Test
    fun aRunningToolCallIsCancelledFromItsDetails() {
        connect()
        val key = open(host.runningThread)
        val call = checkNotNull(model.store.host(key.host)?.snapshot?.items?.single { it.threadId == key.thread && it.isToolInFlight })
        compose.onNodeWithContentDescription("Open work details").performClick()
        compose.onNodeWithTag("cancel-tool-${call.id}").performScrollTo().performClick()
        assertEquals(key.thread to call.id, text(acted("cancel_tool"), "id") to text(acted("cancel_tool"), "call"))
        assertNull("the turn itself is left running", host.acted("stop"))
    }

    @Test
    fun aMissingSidebarMacCannotStopOrResumeADifferentMac() {
        connect()
        compose.runOnIdle { model.chooseOrderingHost("offline-mac") }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").assertIsNotEnabled()
        compose.onNodeWithTag("resume-all").assertIsNotEnabled()
    }

    @Test
    fun stopAllSaysWhatItWillDoAndWhatItDid() {
        connect()
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("stop-all").performClick()
        compose.onNodeWithText("1 turn is running", substring = true).assertIsDisplayed()
        assertNull("nothing stops before the confirmation", host.acted("stop_all"))
        compose.onNodeWithTag("stop-all-confirm").performClick()
        assertEquals("true", text(acted("stop_all"), "include_acting"))
        settled { compose.onAllNodesWithText("Stopped 2 threads.", substring = true).fetchSemanticsNodes().isNotEmpty() }

        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("resume-all").performClick()
        acted("resume_all")
    }

    @Test
    fun needsYouShowsWhatElseWaitsAndDismissalIsTheHosts() {
        connect()
        fun need(id: String, kind: String, title: String) =
            Need(id = id, kind = kind, title = title, threadId = host.waitingThread, threadTitle = host.waitingTitle, since = "2026-10-19T17:00:00.000Z", version = "v1")
        host.publishNeeds(
            listOf(
                need("decision", "decision", "Pin the roots or the leaf?").copy(
                    declaredKind = "decision", questionId = "q1", priority = "p1", blockedOn = "Choose a pin",
                    context = "Both chains verify today.", recommendation = "Roots",
                ),
                need("pr", "pr_approval", "Add integration coverage").copy(
                    declaredKind = "pr_approval", action = "merge", url = "https://github.com/example/river-pilot/pull/12",
                    pr = NeedPR(url = "https://github.com/example/river-pilot/pull/12", number = 12),
                ),
                need("action", "decision", "Rotate the staging key").copy(declaredKind = "action", body = "1. Open the vault\n2. Rotate"),
            ),
        )
        settled { model.store.needs.value[host.id]?.needs?.size == 3 }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("needs-inbox").performClick()

        // The decision is its question's row, with what the thread said about it.
        compose.onNodeWithTag("inbox-q1").assertIsDisplayed()
        compose.onNodeWithText("P1 · Choose a pin").assertIsDisplayed()
        compose.onNodeWithText("Both chains verify today.").assertIsDisplayed()
        compose.onNodeWithText("Recommended: Roots").assertIsDisplayed()
        compose.onNodeWithTag("need-decision").assertDoesNotExist()

        // The list composes only what is on screen: bring each card into view before using it.
        fun reveal(tag: String) = compose.onNode(hasScrollToNodeAction()).performScrollToNode(hasTestTag(tag))
        fun listed(id: String) = model.store.needs.value[host.id]?.needs?.firstOrNull { it.id == id }

        reveal("need-pr")
        compose.onNodeWithTag("need-pr").assertIsDisplayed()
        compose.onNodeWithText("PR · merge").assertIsDisplayed()
        compose.onNodeWithTag("open-need-pr").assertIsEnabled()
        compose.onNodeWithTag("complete-need-pr").assertDoesNotExist()

        // Done resolves an action; the host takes it off the list.
        reveal("complete-need-action")
        compose.onNodeWithTag("complete-need-action").performClick()
        assertEquals(listOf(host.waitingThread, "action", "v1"), listOf("id", "need", "version").map { text(acted("complete_need"), it) })
        settled { listed("action") == null }

        // Dismissed, the card moves under Dismissed, and Restore puts it back.
        reveal("dismiss-need-pr")
        compose.onNodeWithTag("dismiss-need-pr").performClick()
        acted("dismiss_need")
        settled { listed("pr")?.dismissed == true }
        compose.waitForIdle()
        compose.onNodeWithTag("dismiss-need-pr").assertDoesNotExist()
        reveal("needs-dismissed")
        compose.onNodeWithTag("needs-dismissed").assertTextContains("Dismissed (1)").performClick()
        reveal("restore-need-pr")
        compose.onNodeWithTag("restore-need-pr").performClick()
        acted("restore_need")
        settled { listed("pr")?.dismissed == false }
        compose.waitForIdle()
        reveal("dismiss-need-pr")
        compose.onNodeWithTag("needs-dismissed").assertDoesNotExist()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun aPictureInAReplyIsReadFromTheThreadsFolderOnItsMac() {
        connect()
        val key = open(host.runningThread)
        val cwd = checkNotNull(model.store.host(key.host)?.thread(key.thread)?.cwd)
        host.publishItem(key.thread, "with-chart", "assistant", "The run finished.\n\n![Loss curve](out/chart.png)", 30)
        waitFor("picture")
        compose.onNodeWithContentDescription("Loss curve").assertIsDisplayed()
        val read = host.imageReads.single()
        assertEquals("out/chart.png" to cwd, text(read, "path") to text(read, "cwd"))
        compose.onNodeWithTag("picture").performClick()
        compose.onNodeWithTag("picture-whole", useUnmergedTree = true).assertExists()
    }

    @Test
    fun aThreadSentAsATitleAloneReadsNoPictureFromAFolderItDoesNotKnow() {
        connect()
        val retired = "00000000-0000-4000-8000-00000000dead"
        host.retiredTitle = retired to "Shipped last week"
        compose.runOnIdle { model.store.resync() }
        settled { model.store.host(host.id)?.thread(retired) != null }
        val key = open(retired)
        host.publishItem(key.thread, "with-chart", "assistant", "The run finished.\n\n![Loss curve](out/chart.png)\n\n![Saved plan](/data/attachments/ab12.png)", 30)
        // Without the thread's folder, `out/chart.png` would be read from the computer's own: another file, or none.
        waitFor("picture-unread")
        compose.onNodeWithTag("picture-unread").assertTextContains("Loss curve")
        // A path from the root needs no folder.
        waitFor("picture")
        assertEquals(listOf("/data/attachments/ab12.png"), host.imageReads.map { text(it, "path") })
        // And the menu offers no model picker: the settings it would send back are not known either.
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithTag("thread-model").assertDoesNotExist()
    }

    @After
    fun disconnect() {
        if (::relay.isInitialized) runBlocking { relay.close() }
    }

    private fun openInbox() {
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("needs-inbox").performClick()
    }

    @Test
    @Config(qualifiers = "ar-rXB-ldrtl-w411dp-h891dp")
    fun anApprovalStaysPendingAcrossTheInboxAndThreadUntilTheHostResolvesIt() {
        connect()
        val resources = RuntimeEnvironment.getApplication().resources
        assertEquals(View.LAYOUT_DIRECTION_RTL, resources.configuration.layoutDirection)
        openInbox()
        compose.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("approve"))
        val allow = compose.onNodeWithTag("approve")
        val deny = compose.onNodeWithTag("deny")
        allow.assertTextEquals(resources.getString(R.string.approval_allow))
        deny.assertTextEquals(resources.getString(R.string.approval_deny))
        val allowBounds = allow.getBoundsInRoot()
        val denyBounds = deny.getBoundsInRoot()
        assertTrue(allowBounds.right < denyBounds.left)
        assertEquals((denyBounds.right - denyBounds.left).value, (allowBounds.right - allowBounds.left).value, 1f)
        allow.performClick()
        compose.waitUntil(10_000) { host.approvals.isNotEmpty() }
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        val heading = compose.onNodeWithText(resources.getString(R.string.approval_heading))
        assertTrue(heading.fetchSemanticsNode().config.contains(SemanticsProperties.Heading))
        allow.assertIsNotEnabled().assertTextEquals(resources.getString(R.string.request_sending))
        deny.assertIsNotEnabled()
        compose.onNodeWithTag("back").performClick()
        compose.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("approve"))
        deny.assertIsNotEnabled()
        host.resolveRequest("ap1")
        host.finishApproval()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.approvals.pending.value.isEmpty()
        }
        allow.assertDoesNotExist()
        assertEquals(1, host.approvals.size)
    }

    @Test
    fun aCutApprovalNamesItsComputerAndCannotBeAllowedUntilItShowsInFull() {
        connect()
        val resources = RuntimeEnvironment.getApplication().resources
        val full = host.approvalText
        // The card judges only the item it is given: here the computer's copy arrives cut short.
        host.cutRequest("ap1", full.take(12), textBytes = 2048)
        openInbox()
        compose.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("approve"))
        val allow = compose.onNodeWithTag("approve")
        val deny = compose.onNodeWithTag("deny")
        fun waitsWith(message: String) {
            compose.waitUntil(10_000) {
                ShadowLooper.idleMainLooper()
                compose.onAllNodesWithText(message).fetchSemanticsNodes().isNotEmpty()
            }
            allow.assertIsNotEnabled()
            deny.assertIsEnabled()
            compose.onNodeWithTag("approval-load-ap1").assertHasClickAction()
        }
        val name = model.store.host(host.id)!!.name
        compose.onNodeWithTag("approval-computer-ap1").assertTextEquals(resources.getString(R.string.approval_on_computer, name))
        waitsWith(resources.getString(R.string.approval_cut_loading))

        host.cutRequest("ap1", full.take(12), textBytes = ThreadStore.AUTO_TEXT_BYTES + 1)
        waitsWith(resources.getString(R.string.approval_cut_too_long, (ThreadStore.AUTO_TEXT_BYTES + 1 + 1023) / 1024))

        host.cutRequest("ap1", full, textBytes = null)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodesWithTag("approval-wait-ap1").fetchSemanticsNodes().isEmpty()
        }
        allow.assertIsEnabled()
        deny.assertIsEnabled()
        compose.onNodeWithText(full).assertIsDisplayed()
    }

    @Test
    fun tryAgainOnACutApprovalFromAComputerWithoutTurnsReloadsItsRequest() {
        connect()
        val resources = RuntimeEnvironment.getApplication().resources
        val full = host.approvalText
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        host.cutRequest("ap1", full.take(12), textBytes = 2048)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodesWithText(resources.getString(R.string.approval_cut_loading)).fetchSemanticsNodes().isNotEmpty()
        }
        compose.onNodeWithTag("approve").assertIsNotEnabled()
        // The computer serves no turns, so it has no read of the rest: the button asks it again.
        assertEquals(false, model.store.host(host.id)!!.turns)
        host.relist("ap1", full)
        val snapshots = host.snapshotReads
        compose.onNodeWithTag("approval-load-ap1").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodesWithTag("approval-wait-ap1").fetchSemanticsNodes().isEmpty()
        }
        assertTrue(host.snapshotReads > snapshots)
        compose.onNodeWithTag("approve").assertIsEnabled()
    }

    @Test
    fun tappingTryAgainTwiceAsksAComputerWithoutTurnsForOneSnapshot() {
        connect()
        val resources = RuntimeEnvironment.getApplication().resources
        val full = host.approvalText
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        host.cutRequest("ap1", full.take(12), textBytes = 2048)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodesWithText(resources.getString(R.string.approval_cut_loading)).fetchSemanticsNodes().isNotEmpty()
        }
        host.relist("ap1", full)
        host.holdSnapshots = true
        val snapshots = host.snapshotReads
        compose.onNodeWithTag("approval-load-ap1").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            host.snapshotReads == snapshots + 1 && model.store.host(host.id)?.syncing == true
        }
        // The first answer is on its way: a second tap must not ask again and discard it.
        compose.onNodeWithTag("approval-load-ap1").performClick()
        compose.waitForIdle()
        host.releaseSnapshots()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            compose.onAllNodesWithTag("approval-wait-ap1").fetchSemanticsNodes().isEmpty()
        }
        assertEquals(snapshots + 1, host.snapshotReads)
        compose.onNodeWithTag("approve").assertIsEnabled()
    }

    @Test
    fun aCutTranscriptCopyOfARequestTheComputerNoLongerListsOffersNoAllow() {
        connect()
        // The page holds the request cut short; the computer's current list no longer has it.
        host.listOnlyOnPages("ap1", host.approvalText.take(12), textBytes = 2048)
        compose.runOnIdle { model.store.resync(host.id) }
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.host(host.id)?.snapshot?.items?.none { it.id == "ap1" } == true
        }
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.transcript(key).items.any { it.id == "ap1" && it.textBytes != null }
        }
        assertTrue(compose.onAllNodesWithText(host.approvalText.take(12), substring = true).fetchSemanticsNodes().isNotEmpty())
        compose.onNodeWithTag("approve").assertDoesNotExist()
        compose.onNodeWithTag("deny").assertDoesNotExist()
    }

    @Test
    fun anApprovalNamesItsComputerWithOnlyOneComputerPaired() {
        connect()
        val resources = RuntimeEnvironment.getApplication().resources
        assertEquals(1, model.store.hosts.value.size)
        openInbox()
        compose.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("approve"))
        val name = model.store.host(host.id)!!.name
        compose.onNodeWithTag("approval-computer-ap1").assertTextEquals(resources.getString(R.string.approval_on_computer, name))
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        compose.onNodeWithTag("approval-computer-ap1").assertTextEquals(resources.getString(R.string.approval_on_computer, name))
        compose.onNodeWithTag("approve").assertIsEnabled()
    }

    @Test
    fun theInboxConfirmsEmptyOnlyAfterEveryKnownHostHasRefreshed() {
        connect()
        host.holdSecondSnapshot = true
        host.publishMacs(includeSecond = true)
        openInbox()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.hosts.value.any { it.id != host.id && it.syncing }
        }
        compose.onNodeWithTag("inbox-unavailable").assertIsDisplayed()
        compose.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("inbox-ap1"))
        compose.onNodeWithTag("inbox-ap1").assertIsDisplayed()
        host.resolveRequest("ap1")
        host.resolveRequest("q1")
        host.publishMacs(includeSecond = false)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.hosts.value.any { it.id != host.id && !it.online } &&
                model.store.host(host.id)?.snapshot?.items?.none { it.isPendingRequest } == true
        }
        compose.onNodeWithTag("inbox-unavailable").assertIsDisplayed()
        compose.onNodeWithTag("inbox-empty").assertDoesNotExist()
        host.holdSecondSnapshot = false
        host.publishMacs(includeSecond = true)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.hosts.value.all { it.online && it.syncGeneration > 0 && !it.syncing }
        }
        // Each host's needs reply can arrive after its snapshot.
        waitFor("inbox-empty")
        compose.onNodeWithTag("inbox-empty").assertIsDisplayed()
        compose.onNodeWithTag("inbox-unavailable").assertDoesNotExist()
    }

    @Test
    fun aPreviouslyEmptyNeedsListMustBeConfirmedAgainAfterAChange() {
        connect()
        host.resolveRequest("ap1")
        host.resolveRequest("q1")
        openInbox()
        val empty = compose.onNodeWithTag("inbox-empty")
        fun waitForEmpty() = compose.waitUntil(10_000) {
            compose.onAllNodesWithTag("inbox-empty").fetchSemanticsNodes().size == 1
        }
        waitForEmpty()
        empty.assertIsDisplayed()

        host.holdNeeds = true
        host.publishNeeds(emptyList())
        compose.waitUntil(10_000) { ShadowLooper.idleMainLooper(); host.heldNeeds.isNotEmpty() }
        compose.onNodeWithTag("inbox-unavailable").assertIsDisplayed()
        empty.assertDoesNotExist()

        host.failHeldNeeds()
        compose.waitUntil(10_000) { ShadowLooper.idleMainLooper(); model.store.error.value != null }
        compose.onNodeWithTag("inbox-unavailable").assertIsDisplayed()
        empty.assertDoesNotExist()

        host.holdNeeds = false
        host.publishNeeds(emptyList())
        waitForEmpty()
        empty.assertIsDisplayed()
        compose.onNodeWithTag("inbox-unavailable").assertDoesNotExist()
    }

    @Test
    fun markUnreadKeepsTheHostEchoAndReopeningAcknowledgesIt() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        fun unread() = model.store.host(key.host)?.thread(key.thread)?.unread == true
        fun afterEvents(check: () -> Boolean): () -> Boolean = {
            ShadowLooper.idleMainLooper()
            check()
        }
        fun markUnread(stage: String) {
            compose.onNodeWithContentDescription("Thread options").performClick()
            compose.onNodeWithText("Mark as unread").performClick()
            compose.waitUntil(stage, 10_000, afterEvents { host.heldMarks.isNotEmpty() })
        }

        host.holdMarkUnread = true
        host.publishUnread(key.thread, true)
        compose.waitUntil("the initial unread event arrives", 10_000, afterEvents { unread() })
        compose.runOnIdle { model.open(key) }
        compose.waitUntil("opening the thread acknowledges the initial unread event", 10_000, afterEvents { !unread() })
        markUnread("the host receives the first unread action")
        // The host can publish the change before it confirms the menu action.
        host.publishUnread(key.thread, true)
        compose.waitUntil("the change is visible before the RPC result", 10_000, afterEvents { unread() })
        compose.onNodeWithContentDescription("Updating read status").assertIsDisplayed()
        compose.onNodeWithTag("settings").assertIsDisplayed().assertHasClickAction()
        host.finishMark()
        compose.waitUntil("the confirmed change returns to the previous screen", 10_000, afterEvents { model.route == null })
        assertTrue(unread())
        assertEquals(listOf(false, true), host.readChanges.toList())

        compose.runOnIdle { model.open(key) }
        compose.waitUntil("reopening the thread acknowledges the reminder", 10_000, afterEvents { !unread() })
        markUnread("the host receives the unread action it will reject")
        host.finishMark(error = "Read state could not be updated")
        compose.waitUntil("the rejected change reaches the store", 10_000, afterEvents { model.store.error.value != null })
        compose.onNodeWithContentDescription("Thread options").assertIsDisplayed()
        assertEquals(key, model.route)
        host.publishUnread(key.thread, true)
        compose.waitUntil("new unread activity is acknowledged after the rejection", 10_000, afterEvents { host.readChanges.size >= 5 && !unread() })
        assertEquals(listOf(false, true, false, true, false), host.readChanges.toList())

        // The change reached the host even when its RPC result was lost.
        markUnread("the host receives the unread action whose result times out")
        host.publishUnread(key.thread, true)
        compose.waitUntil("the host echoes the change before timing out", 10_000, afterEvents { unread() })
        host.finishMark(error = "Response timed out")
        compose.waitUntil("the echoed change survives a lost RPC result", 10_000, afterEvents { model.route == null })
        assertTrue(unread())

        compose.runOnIdle { model.open(key) }
        compose.waitUntil("reopening the thread acknowledges the echoed change", 10_000, afterEvents { !unread() })
        markUnread("the host receives the unread action before navigation")
        val other = ThreadKey(host.id, host.waitingThread)
        compose.runOnIdle { model.open(other) }
        compose.waitUntil("the destination transcript is loaded", 10_000, afterEvents { model.store.transcript(other).loaded })
        host.finishMark()
        val marker = "after-unread-result"
        host.publishItem(other.thread, marker, "assistant", "Ready for review", 100)
        compose.waitUntil("the destination receives the event following the RPC result", 10_000, afterEvents {
            model.store.transcript(other).items.any { it.id == marker }
        })
        assertEquals(other, model.route)
    }

    /** Accessibility uses touch bounds, which can be larger than the painted icon button. */
    private fun accessibleTarget(node: SemanticsNodeInteraction) {
        node.assertIsDisplayed().assertHasClickAction()
        val root = compose.onRoot().fetchSemanticsNode().boundsInRoot
        val visible = node.fetchSemanticsNode().touchBoundsInRoot.intersect(root)
        val minimum = 48f * compose.density.density
        assertTrue("Visible touch target ${visible.size}, expected 48dp in each direction", visible.width + 0.5f >= minimum && visible.height + 0.5f >= minimum)
    }

    @Test
    @Config(qualifiers = "w360dp-h800dp-night")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun floatingDockHasNamedIconTabsAndASeparateMessageButton() {
        connect()
        val dock = compose.onNodeWithTag("floating-navigation").fetchSemanticsNode().boundsInRoot
        val root = compose.onRoot().fetchSemanticsNode().boundsInRoot
        assertTrue(dock.left > root.left && dock.right < root.right && dock.bottom < root.bottom)
        val message = compose.onNodeWithContentDescription("New message")
        accessibleTarget(message)
        val button = message.fetchSemanticsNode().boundsInRoot
        assertTrue(button.left > dock.right && button.right < root.right)
        assertEquals(dock.center.y, button.center.y, 1f)
        assertEquals(root.center.x, (dock.left + button.right) / 2, 1f)
        assertEquals(button.width, button.height, 1f)
        compose.onNodeWithText("New message").assertDoesNotExist()
        for (name in listOf("Threads", "Pull requests", "Search")) {
            val tab = compose.onNode(hasContentDescription(name) and hasAnyAncestor(hasTestTag("floating-navigation")))
            accessibleTarget(tab)
            val semantics = tab.fetchSemanticsNode().config
            assertEquals(Role.Tab, semantics[SemanticsProperties.Role])
            assertTrue(semantics.getOrElseNullable(SemanticsProperties.Text) { null }.orEmpty().none { it.text == name })
            tab.performClick().assertIsSelected()
        }
        val preview = File(File("build/reports/navigation").apply { mkdirs() }, "floating-dock.png")
        preview.outputStream().use { compose.onRoot().captureToImage().asAndroidBitmap().compress(Bitmap.CompressFormat.PNG, 100, it) }
        message.performClick()
        compose.onNodeWithTag("new-message-text").assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "w440dp-h510dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun composerGrowsThroughSixLinesThenKeepsSendWithinReach() {
        connect()
        val row = compose.onNodeWithTag("thread-${host.waitingThread}")
        row.performScrollTo()
        accessibleTarget(row)
        accessibleTarget(compose.onNodeWithTag("new-message"))
        row.performClick()

        val field = compose.onNodeWithTag("composer")
        fun height() = field.getBoundsInRoot().let { (it.bottom - it.top).value }
        field.performTextReplacement("First")
        val one = height()
        assertTrue("Single-line field was ${one}dp", one in 47f..49f)
        field.performTextReplacement("A line of natural wrapping text. ".repeat(6))
        assertTrue("Wrapped input should grow the field", height() > one)
        field.performTextReplacement((1..4).joinToString("\n") { "Line $it" })
        val four = height()
        field.performTextReplacement((1..6).joinToString("\n") { "Line $it" })
        val six = height()
        assertTrue("Four lines were ${four}dp and six were ${six}dp", six > four)
        field.performTextReplacement((1..12).joinToString("\n") { "Line $it" })
        assertEquals("Long drafts should scroll within the six-line field", six, height(), 1f)
        accessibleTarget(compose.onNodeWithTag("send"))
        accessibleTarget(compose.onNodeWithTag("answer"))
        accessibleTarget(compose.onNodeWithTag("skip"))
        accessibleTarget(compose.onNodeWithTag("dismiss"))
        compose.onNodeWithTag("read-question").assertDoesNotExist()
        val card = compose.onNodeWithTag("docked-question").getBoundsInRoot()
        val cardHeight = card.bottom - card.top
        assertTrue("Two choices with the keyboard-sized viewport took $cardHeight", cardHeight.value in 220f..250f)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun conversationShowsTimesOnRequestAndKeepsTheDraftInSettings() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        compose.runOnIdle { model.open(key) }
        // The page reaches the store on the main thread, which nothing else here runs once the screen is still.
        settled { model.store.transcript(key).loaded }
        host.publishStatus(key.thread, ThreadStatus.Idle)
        host.publishItem(key.thread, "layout-request", "user", "What changed in the thread view?", 90)
        host.publishItem(key.thread, "layout-update", "assistant", "I checked the conversation screen.", 91)
        host.publishItem(key.thread, "layout-reply", "assistant", "Use the **options menu** for timestamps and settings.", 92, "2025-05-12T08:10:00Z", answers = "layout-request")
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.transcript(key).items.any { it.id == "layout-reply" }
        }
        compose.onNodeWithTag("assistant-layout-reply").assertIsDisplayed()
        val age = compose.onNodeWithTag("age-layout-reply")
        age.assertDoesNotExist()
        val answered = compose.onNodeWithTag("answered-layout-request")
        answered.assertTextEquals("↳ Answered").assertHasClickAction()
        compose.onNodeWithTag("send").assertIsNotEnabled()
        val preview = File(File("build/reports/conversation").apply { mkdirs() }, "thread.png")
        preview.outputStream().use { compose.onRoot().captureToImage().asAndroidBitmap().compress(Bitmap.CompressFormat.PNG, 100, it) }
        val options = compose.onNodeWithContentDescription("Thread options")
        options.performClick()
        compose.onNodeWithText("Show timestamps").performClick()
        age.assertIsDisplayed()
        answered.assertTextContains("Answered ·", substring = true)
        val composer = compose.onNodeWithTag("composer")
        composer.performTextInput("Follow up")
        options.performClick()
        compose.onNodeWithText("Settings").performClick()
        compose.onNodeWithText("Done").performClick()
        composer.assertTextContains("Follow up")
        age.assertIsDisplayed()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun delayedSendConfirmationKeepsTheOlderReplyBeingRead() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        compose.runOnIdle { model.open(key) }
        // The page reaches the store on the main thread, which nothing else here runs once the screen is still.
        settled { model.store.transcript(key).loaded }
        for (seq in 1..45) host.publishItem(key.thread, "history-$seq", "assistant", "Transcript entry $seq", seq, "2025-05-12T08:10:00Z")
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.transcript(key).items.any { it.id == "history-45" }
        }

        val options = compose.onNodeWithContentDescription("Thread options")
        options.performClick()
        compose.onNodeWithText("Show timestamps").performClick()
        compose.onNodeWithTag("age-history-45").assertIsDisplayed()
        compose.onNodeWithTag("jump-to-latest").assertDoesNotExist()

        val prompt = "Check the latest reply"
        compose.onNodeWithTag("composer").performTextInput(prompt)
        compose.onNodeWithTag("send").performClick()
        compose.waitUntil(10_000) { host.sends.isNotEmpty() }
        compose.onNode(hasScrollToIndexAction()).performTouchInput { swipeDown() }
        compose.onNodeWithTag("jump-to-latest").assertIsDisplayed()
        val anchor = checkNotNull(model.store.transcript(key).scrollAnchor)
        val row = compose.onNodeWithTag("assistant-${anchor.itemId}")
        options.performClick()
        compose.onNodeWithText("Hide timestamps").performClick()
        compose.onNodeWithTag("jump-to-latest").assertIsDisplayed()
        val top = row.getBoundsInRoot().top

        val action = host.sends.element().getValue("args").jsonObject.getValue("action").jsonObject
        host.publishItem(key.thread, action.getValue("request").jsonPrimitive.content, "user", prompt, 46)
        host.publishItem(key.thread, "fresh-reply", "assistant", "A new reply arrived", 47)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.pending.value[key].isNullOrEmpty() && model.store.transcript(key).items.any { it.id == "fresh-reply" }
        }
        compose.waitForIdle()
        compose.onNodeWithTag("jump-to-latest").assertIsDisplayed()
        assertEquals(top.value, row.getBoundsInRoot().top.value, 1f)
        compose.onNodeWithTag("jump-to-latest").performClick()
        compose.onNodeWithTag("assistant-fresh-reply").assertIsDisplayed()
    }

    @Test
    @Config(qualifiers = "w360dp-h800dp-night")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun questionControlsAndComposerStayReachableAtLargeType() {
        connect()
        compose.runOnIdle { fontScale.floatValue = 1.8f }
        accessibleTarget(compose.onNodeWithTag("tab-Threads"))
        val row = compose.onNodeWithTag("thread-${host.waitingThread}")
        row.performScrollTo()
        accessibleTarget(row)
        row.performClick()
        for (tag in listOf("skip", "dismiss")) {
            val action = compose.onNodeWithTag(tag)
            action.performScrollTo()
            accessibleTarget(action)
        }
        val field = compose.onNodeWithTag("composer")
        field.performTextReplacement("Use the roots")
        accessibleTarget(field)
        val send = compose.onNodeWithTag("send")
        accessibleTarget(send)
        send.performClick()
        compose.waitUntil(10_000) { host.answers.isNotEmpty() }
    }

    @Test
    @Config(qualifiers = "w320dp-h420dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun narrowThreadCanSendAtDoubleTypeWithKeyboardSizedViewport() {
        connect()
        // Exercise the space left to the app by a visible IME. Robolectric does not run an input-method process.
        compose.runOnIdle {
            fontScale.floatValue = 2f
            model.open(ThreadKey(host.id, host.waitingThread))
        }
        val field = compose.onNodeWithTag("composer")
        field.assertIsDisplayed().performClick().performTextInput("Keep the roots")
        accessibleTarget(field)
        val send = compose.onNodeWithTag("send")
        accessibleTarget(send)
        send.performClick()
        compose.waitUntil(10_000) { host.answers.isNotEmpty() }
    }

    @Test
    fun triageAnswersOnTheOwningMacFromTheComposer() {
        connect()
        val filter = compose.onNodeWithTag("focus-needs-you")
        assertEquals(Role.RadioButton, filter.fetchSemanticsNode().config[SemanticsProperties.Role])
        filter.performClick().assertIsSelected()
        compose.onNodeWithTag("thread-${host.waitingThread}").performScrollTo().performClick()
        val option = compose.onNodeWithTag("option-Roots")
        assertEquals(Role.RadioButton, option.fetchSemanticsNode().config[SemanticsProperties.Role])
        option.performClick()
        option.performClick()
        compose.onNodeWithTag("composer").performTextInput("Use the roots")
        compose.onNodeWithTag("send").performClick()

        compose.waitUntil(10_000) { host.answers.isNotEmpty() }
        val frame = host.answers.element()
        val args = frame.getValue("args").jsonObject
        assertEquals(host.id, frame.getValue("host").jsonPrimitive.content)
        assertEquals(host.waitingThread, args.getValue("threadId").jsonPrimitive.content)
        val answer = args.getValue("answers").jsonObject.values.single().jsonObject
        assertTrue(answer["selected"]?.jsonArray.isNullOrEmpty())
        assertEquals("Use the roots", answer.getValue("text").jsonPrimitive.content)
    }

    @Test
    fun dockedAnswerSubmitsAChoiceWithoutTyping() {
        connect()
        compose.onNodeWithTag("thread-${host.waitingThread}").performScrollTo().performClick()
        compose.onNodeWithTag("option-Leaf").performClick().assertIsSelected()
        compose.onNodeWithTag("send").assertIsNotEnabled()
        compose.onNodeWithTag("answer").performClick()
        compose.waitUntil(10_000) { host.answers.isNotEmpty() }
        val answer = host.answers.element().getValue("args").jsonObject.getValue("answers").jsonObject.getValue("q1").jsonObject
        assertEquals("Leaf", answer.getValue("selected").jsonArray.single().jsonPrimitive.content)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun expandingABatchKeepsTheCurrentQuestionAndBothAnswers() {
        connect(followUpQuestion = "Which changes should ship? ".repeat(36))
        compose.onNodeWithTag("thread-${host.waitingThread}").performScrollTo().performClick()
        val first = compose.onNodeWithContentDescription("Question 1 of 2")
        val second = compose.onNodeWithContentDescription("Question 2 of 2")
        accessibleTarget(first.assertIsSelected())
        accessibleTarget(second.assertIsNotSelected())
        compose.onNodeWithTag("next").assertIsNotEnabled()
        second.performClick().assertIsSelected()
        compose.onNodeWithTag("answer").assertIsNotEnabled()
        first.performClick()
        compose.onNodeWithTag("option-Roots").performClick()
        assertEquals("Answered", first.fetchSemanticsNode().config[SemanticsProperties.StateDescription])
        compose.onNodeWithTag("next").performClick()
        second.assertIsSelected()
        compose.onNodeWithTag("read-question").performScrollTo().performClick()
        val inSheet = hasAnyAncestor(hasTestTag("expanded-question"))
        compose.onNode(hasTestTag("answer-text-q2") and inSheet).performScrollTo().performTextInput("Ship the reviewed changes")
        compose.onNode(hasContentDescription("Question 1 of 2") and inSheet).performClick()
        compose.onNode(hasTestTag("option-Roots") and inSheet).assertIsSelected()
        compose.onNode(hasContentDescription("Question 2 of 2") and inSheet).performClick()
        compose.onNode(hasTestTag("answer-text-q2") and inSheet).assertTextContains("Ship the reviewed changes")
        compose.onNode(hasTestTag("answer") and inSheet).assertIsDisplayed().performClick()
        compose.waitUntil(10_000) { host.answers.isNotEmpty() }
        val answers = host.answers.element().getValue("args").jsonObject.getValue("answers").jsonObject
        assertEquals("Roots", answers.getValue("q1").jsonObject.getValue("selected").jsonArray.single().jsonPrimitive.content)
        assertEquals("Ship the reviewed changes", answers.getValue("q2").jsonObject.getValue("text").jsonPrimitive.content)
    }

    @Test
    @Config(qualifiers = "w360dp-h800dp-night")
    fun answerRemainsReachableInDarkModeAtLargeFontScale() {
        connect()
        compose.runOnIdle { fontScale.floatValue = 1.8f }
        compose.onNodeWithTag("focus-needs-you").performScrollTo().performClick()
        compose.onNodeWithTag("thread-${host.waitingThread}").performScrollTo().performClick()
        compose.onNodeWithTag("composer").assertIsDisplayed().performClick().performTextInput("Readable")
        compose.onNodeWithTag("send").assertIsDisplayed().performClick()
        compose.waitUntil(10_000) { host.answers.isNotEmpty() }
        compose.runOnIdle { assertTrue(surfaceLuminance < 0.5f) }
    }

    @Test
    fun legacyMacKeepsTheDraftWhenAnExistingRecipientIsChosen() {
        connect(newThreads = false)
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("new-message").performClick()
        compose.onNodeWithText("Choose a thread").assertIsDisplayed()
        val prompt = "Check the certificate chain"
        compose.onNodeWithTag("new-message-text").performTextInput(prompt)
        compose.onNodeWithTag("new-message-send").assertIsNotEnabled()
        compose.onNodeWithText(host.waitingTitle).performScrollTo().performClick()
        compose.onNodeWithTag("new-message-text").assertTextContains(prompt)
        compose.onNodeWithTag("new-message-send").assertIsDisplayed().performClick()
        compose.waitUntil(10_000) { host.sends.isNotEmpty() }
        val sent = host.sends.element()
        assertEquals(host.id, sent.getValue("host").jsonPrimitive.content)
        val action = sent.getValue("args").jsonObject.getValue("action").jsonObject
        assertEquals(host.waitingThread, action.getValue("id").jsonPrimitive.content)
        assertEquals(prompt, action.getValue("prompt").jsonPrimitive.content)
        assertTrue(host.creations.isEmpty())
        compose.onNodeWithTag("composer").assertIsDisplayed()
        compose.onNodeWithTag("back").performClick()
        compose.onNodeWithTag("tab-Search").assertIsSelected()
    }

    @Test
    fun newMessageStartsAThreadOnTheShownMacAndOpensIt() {
        connect()
        compose.onNodeWithTag("new-message").performClick()
        compose.onNodeWithText("New thread").assertIsDisplayed()
        val header = compose.onNodeWithText("New message").getBoundsInRoot()
        val cancel = compose.onNodeWithText("Cancel").getBoundsInRoot()
        val editor = compose.onNodeWithTag("new-message-text").getBoundsInRoot()
        assertTrue(cancel.right <= header.left)
        assertEquals((editor.left.value + editor.right.value) / 2, (header.left.value + header.right.value) / 2, 1f)
        val prompt = "Review build timing"
        compose.onNodeWithTag("new-message-text").performTextInput(prompt)
        compose.onNodeWithTag("new-message-send").assertIsDisplayed().performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            host.creations.isNotEmpty() && model.route?.thread != null
        }
        val created = host.creations.element()
        val args = created.getValue("args").jsonObject
        assertEquals(host.id, created.getValue("host").jsonPrimitive.content)
        assertEquals(prompt, args.getValue("prompt").jsonPrimitive.content)
        assertTrue(args.getValue("request").jsonPrimitive.content.isNotBlank())
        assertEquals(args.getValue("id").jsonPrimitive.content, model.route?.thread)
        compose.onNodeWithText(prompt).assertIsDisplayed()
        compose.onNodeWithTag("composer").assertIsDisplayed()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun openingAPullRequestsThreadReturnsToPullRequests() {
        connect()
        compose.onNodeWithTag("tab-PullRequests").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.dashboard.snapshots.value[host.id]?.prs?.isNotEmpty() == true
        }
        compose.onNodeWithText("1 ready to merge").assertIsDisplayed()
        compose.onNodeWithText("1 ready").assertIsDisplayed()
        val row = compose.onNodeWithTag("pr-pr-check")
        row.assertTextContains("Checks passed").assertTextContains("Approved").assertHasClickAction()
        val preview = File(File("build/reports/dashboard").apply { mkdirs() }, "pull-requests.png")
        preview.outputStream().use { compose.onRoot().captureToImage().asAndroidBitmap().compress(Bitmap.CompressFormat.PNG, 100, it) }
        row.performScrollTo().performTouchInput { longClick() }
        compose.onNodeWithText("Copy link").performClick()
        val clipboard = RuntimeEnvironment.getApplication().getSystemService(android.content.ClipboardManager::class.java)
        assertEquals(model.dashboard.snapshots.value.getValue(host.id).prs.single().url, clipboard.primaryClip?.getItemAt(0)?.text?.toString())
        row.performTouchInput { longClick() }
        compose.onNodeWithText("Open thread").performClick()
        compose.onNodeWithTag("composer").assertIsDisplayed()
        compose.onNodeWithTag("back").performClick()
        compose.onNodeWithTag("tab-PullRequests").assertIsSelected()
        compose.onNodeWithText(host.prTitle).assertIsDisplayed()
    }

    @Test
    fun offlineMacWithoutADashboardRemainsVisibleAlongsideOtherResults() {
        connect()
        host.holdSecondDashboard = true
        host.publishMacs(includeSecond = true)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            host.id in model.dashboard.snapshots.value && model.store.hosts.value.any { it.name == "Mac mini" && it.snapshot != null }
        }
        host.publishMacs(includeSecond = false)
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.store.hosts.value.any { it.name == "Mac mini" && !it.online }
        }
        compose.onNodeWithTag("tab-PullRequests").performClick()
        compose.onNodeWithText(host.prTitle).assertIsDisplayed()
        val notice = compose.onNodeWithText("Waiting for Mac mini to reconnect.")
        notice.assertIsDisplayed()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithText("Reviewed the Android layout").assertIsDisplayed()
        notice.assertIsDisplayed()
    }

    @Test
    fun identicalSearchResultsShowTheirMacAndOpenThatMacsThread() {
        connect()
        host.publishMacs(includeSecond = true)
        settled { model.store.hosts.value.size == 2 && model.store.hosts.value.all { it.snapshot != null } }
        val macs = model.store.hosts.value
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("search-field").performTextInput(host.waitingTitle)

        for (mac in macs) {
            val result = compose.onNode(hasText(host.waitingTitle) and hasText(mac.name, substring = true))
            result.performScrollTo().assertIsDisplayed()
            val detail = result.fetchSemanticsNode().config[SemanticsProperties.Text].single { it.text != host.waitingTitle }.text
            assertTrue(detail.startsWith(mac.name))
            result.assertTextContains("River Pilot", substring = true)
            result.assertTextContains("Asked you a question", substring = true)
            result.performClick()
            assertEquals(ThreadKey(mac.id, host.waitingThread), model.route)
            compose.onNodeWithTag("back").performClick()
        }
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun returningFromASearchResultKeepsTheQuery() {
        connect()
        compose.onNodeWithTag("tab-Search").performClick()
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            model.dashboard.snapshots.value[host.id]?.history?.isNotEmpty() == true
        }
        compose.onNodeWithText("TODAY").assertIsDisplayed()
        compose.onNodeWithText("Reviewed the Android layout").assertIsDisplayed()
        val preview = File(File("build/reports/dashboard").apply { mkdirs() }, "search.png")
        preview.outputStream().use { compose.onRoot().captureToImage().asAndroidBitmap().compress(Bitmap.CompressFormat.PNG, 100, it) }
        compose.onNodeWithText("Reviewed the Android layout").performClick()
        compose.onNodeWithTag("composer").assertIsDisplayed()
        compose.onNodeWithTag("back").performClick()
        compose.onNodeWithTag("search-field").performTextInput("pinning")
        compose.onNodeWithText(host.waitingTitle).performScrollTo().performClick()
        compose.onNodeWithTag("composer").assertIsDisplayed()
        compose.onNodeWithTag("back").performClick()
        compose.onNodeWithTag("search-field").assertTextContains("pinning")
        compose.onNodeWithText(host.waitingTitle).assertIsDisplayed()
    }

    @Test
    fun longTranscriptAdvancesWindowOnUpdatesAndPreservesRevealedHistoryAcrossSettings() {
        connect()
        val key = open(host.runningThread)
        for (seq in 1..150) {
            host.publishItem(key.thread, "win-$seq", "assistant", "Windowed reply $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "win-150" } }
        assertEquals(ai.river.pilot.kit.TranscriptState.WINDOW, model.store.transcript(key).shown.size)
        assertTrue(model.store.transcript(key).hidesEarlier)

        // Streaming more messages while following newest keeps the window bounded at WINDOW.
        for (seq in 151..250) {
            host.publishItem(key.thread, "win-$seq", "assistant", "Windowed reply $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "win-250" } }
        assertEquals(ai.river.pilot.kit.TranscriptState.WINDOW, model.store.transcript(key).shown.size)
        assertEquals("win-250", model.store.transcript(key).shown.last().id)

        // Scroll upward without tapping "Load earlier", open Settings, and receive 100 more messages
        // while Settings is open: returning keeps the same message at the same screen position.
        compose.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("assistant-win-180"))
        compose.waitForIdle()
        val midRow = compose.onNodeWithTag("assistant-win-180").assertIsDisplayed()
        val midTopBefore = midRow.getBoundsInRoot().top.value
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithText("Settings").performClick()
        for (seq in 251..350) {
            host.publishItem(key.thread, "win-$seq", "assistant", "Windowed reply $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "win-350" } }
        compose.onNodeWithText("Done").performClick()
        compose.waitForIdle()
        val midTopAfter = midRow.assertIsDisplayed().getBoundsInRoot().top.value
        assertEquals(midTopBefore, midTopAfter, 4f)

        // Reveal earlier messages, open Settings, and return: the revealed window stays intact.
        compose.onNode(hasScrollToIndexAction()).performScrollToIndex(0)
        compose.onNodeWithTag("load-earlier").assertIsDisplayed().performClick()
        settled { model.store.transcript(key).shown.any { it.id == "win-51" } }
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithText("Settings").performClick()
        compose.onNodeWithText("Done").performClick()
        compose.waitForIdle()
        assertTrue(model.store.transcript(key).shown.any { it.id == "win-51" })

        // Sending a message from older history resumes following newest and unpins the floor so
        // subsequent messages stay bounded at WINDOW.
        compose.onNodeWithTag("composer").performTextInput("Jump back to latest")
        compose.onNodeWithTag("send").performClick()
        settled { host.sends.isNotEmpty() }
        for (seq in 351..470) {
            host.publishItem(key.thread, "win-$seq", "assistant", "Windowed reply $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "win-470" } }
        assertEquals(ai.river.pilot.kit.TranscriptState.WINDOW, model.store.transcript(key).shown.size)
        assertEquals("win-470", model.store.transcript(key).shown.last().id)
    }

    @Test
    fun shortPaginatedLoadEarlierLeavesFollowModeAndResetsWindowOnReturnToNewest() {
        connect()
        val thread = host.runningThread
        fun pageItems(range: IntRange) = JsonArray(
            range.map { seq ->
                buildJsonObject {
                    put("id", "short-$seq")
                    put("threadId", thread)
                    put("seq", seq)
                    put("kind", "assistant")
                    put("display", "reply")
                    put("state", "complete")
                    put("text", "Short page message $seq")
                }
            },
        )
        host.transcriptPages = { args ->
            val before = args["before"]?.jsonPrimitive?.content?.toLongOrNull()
            if (before == null) {
                buildJsonObject {
                    put("threadId", thread)
                    put("items", pageItems(21..22))
                    put("before", 21)
                }
            } else {
                buildJsonObject {
                    put("threadId", thread)
                    put("items", pageItems(1..20))
                }
            }
        }
        val key = open(thread)
        resynced(key)
        assertEquals(21L, model.store.transcript(key).before)

        // "Load earlier" is immediately visible while following newest; tapping it leaves follow mode.
        compose.onNodeWithTag("load-earlier").assertIsDisplayed().performClick()
        settled { model.store.transcript(key).items.any { it.id == "short-1" } }
        compose.waitForIdle()
        assertTrue(model.store.transcript(key).floor != null)

        // Return to newest by sending a message; streaming 120 more entries stays bounded at WINDOW.
        compose.onNodeWithTag("composer").performTextInput("Resume following newest")
        compose.onNodeWithTag("send").performClick()
        settled { host.sends.isNotEmpty() }
        for (seq in 23..145) {
            host.publishItem(key.thread, "short-$seq", "assistant", "Short page message $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "short-145" } }
        assertEquals(ai.river.pilot.kit.TranscriptState.WINDOW, model.store.transcript(key).shown.size)
        assertEquals("short-145", model.store.transcript(key).shown.last().id)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun loadEarlierPreservesReadingRowPositionAndCancelsIfUserScrollsAway() {
        connect()
        val thread = host.runningThread
        fun pageItems(range: IntRange) = JsonArray(
            range.map { seq ->
                buildJsonObject {
                    put("id", "hist-$seq")
                    put("threadId", thread)
                    put("seq", seq)
                    put("kind", "assistant")
                    put("display", "reply")
                    put("state", "complete")
                    put("text", "History message number $seq with enough text to occupy a full row.")
                }
            },
        )
        host.transcriptPages = { args ->
            val before = args["before"]?.jsonPrimitive?.content?.toLongOrNull()
            when (before) {
                null -> buildJsonObject {
                    put("threadId", thread)
                    put("items", pageItems(51..70))
                    put("before", 51)
                }
                51L -> buildJsonObject {
                    put("threadId", thread)
                    put("items", pageItems(26..50))
                    put("before", 26)
                }
                else -> buildJsonObject {
                    put("threadId", thread)
                    put("items", pageItems(1..25))
                }
            }
        }
        val key = open(thread)
        // Reload with our paged responder in case connect() prefetched the default page.
        resynced(key)
        assertEquals(51L, model.store.transcript(key).before)
        // Scroll to the top so "Load earlier" is visible above hist-51 (hist-51 has a positive top offset).
        compose.onNode(hasScrollToIndexAction()).performScrollToIndex(0)
        compose.onNodeWithTag("load-earlier").assertIsDisplayed()
        val firstRow = compose.onNodeWithTag("assistant-hist-51").assertIsDisplayed()
        val topBefore = firstRow.getBoundsInRoot().top.value
        val loadHeight = compose.onNodeWithTag("load-earlier").getBoundsInRoot().bottom.value
        assertTrue("hist-51 starts below the Load earlier header", topBefore >= loadHeight - 2f)

        compose.onNodeWithTag("load-earlier").performClick()
        settled { model.store.transcript(key).items.any { it.id == "hist-26" } }
        compose.waitForIdle()
        val shownTags =
            (1..70).filter { seq ->
                compose.onAllNodesWithTag("assistant-hist-$seq").fetchSemanticsNodes().isNotEmpty()
            }
        assertTrue("expected hist-51 visible, got $shownTags (topBefore=$topBefore)", 51 in shownTags)
        val topAfter = firstRow.assertIsDisplayed().getBoundsInRoot().top.value
        assertEquals(topBefore, topAfter, 4f)

        // Now delay the next earlier page and scroll down to the newest message before it completes;
        // completion must not yank the viewport back up to hist-26.
        compose.onNode(hasScrollToIndexAction()).performScrollToIndex(0)
        compose.onNodeWithTag("load-earlier").assertIsDisplayed()
        host.holdTranscriptPages = true
        compose.onNodeWithTag("load-earlier").performClick()
        settled { host.heldTranscriptPages.isNotEmpty() }
        compose.onNode(hasScrollToIndexAction()).performTouchInput { swipeUp(); swipeUp(); swipeUp() }
        compose.waitForIdle()
        host.releaseTranscriptPage()
        settled { model.store.transcript(key).items.any { it.id == "hist-1" } }
        compose.waitForIdle()
        assertTrue(
            "delayed Load earlier did not yank viewport back to hist-26 after user scrolled",
            compose.onAllNodesWithTag("assistant-hist-26").fetchSemanticsNodes().isEmpty(),
        )
    }
}

/** One Mac from the Rust-generated mobile fixtures answering an in-process relay connection. */
private class MobileFixtureHost(private val newThreads: Boolean, followUpQuestion: String?, private val commands: Boolean = false) : WebSocketConnection {
    private fun fixture(name: String): JsonObject =
        RiverPilotJson.parseToJsonElement(File(System.getProperty("riverPilot.fixtures"), name).readText()).jsonObject

    private val frames = Channel<String>(Channel.UNLIMITED)
    val answers = LinkedBlockingQueue<JsonObject>()
    val sends = LinkedBlockingQueue<JsonObject>()
    val creations = LinkedBlockingQueue<JsonObject>()
    /** Answers the next `create_thread` as a failure after taking it, as an answer that was lost. */
    @Volatile var loseNextCreation = false
    val approvals = LinkedBlockingQueue<JsonObject>()
    val readChanges = LinkedBlockingQueue<Boolean>()

    /** Every action a test's taps sent, as the host would parse it. */
    val actions = LinkedBlockingQueue<JsonObject>()
    val imageReads = LinkedBlockingQueue<JsonObject>()
    val bodyReads = LinkedBlockingQueue<JsonObject>()

    fun publishToolHeader(item: ai.river.pilot.kit.Item) = publish(buildJsonObject {
        put("kind", "item"); put("threadId", item.threadId); put("item", item.toJson())
    })

    fun finishBody(text: String, next: Int?) = runBlocking {
        val frame = bodyReads.last()
        val args = frame.getValue("args").jsonObject
        answer(frame, buildJsonObject {
            put("itemId", args.getValue("itemId")); put("offset", args.getValue("offset"))
            put("bytes", 6); put("hash", "same-body"); put("text", text)
            if (next != null) put("next", next)
        })
    }

    /** This computer's Needs you list, as `needs` serves it. */
    @Volatile var needs = emptyList<Need>()
    /** How many items the computer says it has; more than `needs` when it cut the list. */
    @Volatile var needsTotal: Int? = null
    /** Another name for the second computer: two computers can share one. */
    @Volatile var secondName: String? = null
    /** A read, retired thread the computer sends as a title alone, without its row. */
    @Volatile var retiredTitle: Pair<String, String>? = null

    fun acted(name: String): JsonObject? = actions.firstOrNull { it.getValue("action").jsonPrimitive.content == name }
    val heldMarks = LinkedBlockingQueue<JsonObject>()
    val heldNeeds = LinkedBlockingQueue<JsonObject>()
    val heldTranscriptPages = LinkedBlockingQueue<Pair<JsonObject, JsonElement>>()
    @Volatile var holdNeeds = false
    @Volatile var holdTranscriptPages = false
    @Volatile var transcriptPages: ((JsonObject) -> JsonElement)? = null
    @Volatile var holdSecondSnapshot = false
    @Volatile var holdSecondDashboard = false
    @Volatile var holdMarkUnread = false
    @Volatile var prTitle = "Add integration coverage"
        private set
    private val macs = fixture("relay_hosts.json").getValue("hosts").jsonArray
    private val mac = macs.first()
    val id = mac.jsonObject.getValue("id").jsonPrimitive.content
    @Volatile private var snapshot = fixture("result_snapshot.json").getValue("result").jsonObject.let { original ->
        if (followUpQuestion == null) return@let original
        val items = original.getValue("items").jsonArray.map { entry ->
            val item = entry.jsonObject
            if (item.getValue("kind").jsonPrimitive.content != "question") return@map item
            val request = item.getValue("request").jsonObject
            val questions = request.getValue("questions").jsonArray + buildJsonObject { put("id", "q2"); put("question", followUpQuestion) }
            JsonObject(item + ("request" to JsonObject(request + ("questions" to JsonArray(questions)))))
        }
        JsonObject(original + ("items" to JsonArray(items)))
    }
    val runningThread = snapshot.getValue("threads").jsonArray.map { it.jsonObject }
        .first { it.getValue("status").jsonPrimitive.content == "running" }.getValue("id").jsonPrimitive.content
    private val question = snapshot.getValue("items").jsonArray.map { it.jsonObject }.first { it.getValue("kind").jsonPrimitive.content == "question" }
    val approvalThread = snapshot.getValue("items").jsonArray.map { it.jsonObject }
        .first { it.getValue("kind").jsonPrimitive.content == "approval" }.getValue("threadId").jsonPrimitive.content
    val waitingThread = question.getValue("threadId").jsonPrimitive.content
    val waitingTitle = snapshot.getValue("threads").jsonArray.map { it.jsonObject }
        .first { it.getValue("id").jsonPrimitive.content == waitingThread }.getValue("title").jsonPrimitive.content

    init { publishMacs(includeSecond = false) }

    fun changePullRequestTitle(value: String) {
        prTitle = value
        frames.trySend(buildJsonObject {
            put("type", "event")
            put("host", id)
            put("event", "river-pilot-changed")
            put("payload", JsonObject(emptyMap()))
        }.toString()).getOrThrow()
    }

    fun publishMacs(includeSecond: Boolean) {
        frames.trySend(buildJsonObject {
            put("type", "hosts")
            val named = macs.mapIndexed { index, entry -> if (index == 0 || secondName == null) entry else JsonObject(entry.jsonObject + ("name" to JsonPrimitive(secondName))) }
            put("hosts", if (includeSecond) JsonArray(named) else JsonArray(listOf(mac)))
        }.toString()).getOrThrow()
    }

    override suspend fun receive(): String = frames.receive()
    override suspend fun ping() = Unit
    override fun close() { frames.close() }

    private fun publish(payload: JsonObject, event: String = "river-pilot-event") {
        frames.trySend(buildJsonObject {
            put("type", "event")
            put("host", id)
            put("event", event)
            put("payload", payload)
        }.toString()).getOrThrow()
    }

    private fun row(thread: String) =
        snapshot.getValue("threads").jsonArray.map { it.jsonObject }.single { it.getValue("id").jsonPrimitive.content == thread }

    /** Replaces the list and tells the phone to read it again, as the host does on a change. */
    fun publishNeeds(list: List<Need>) {
        needs = list
        publish(JsonObject(emptyMap()), "river-pilot-needs-changed")
    }

    fun publishError(thread: String, item: String, text: String, seq: Int) = publish(buildJsonObject {
        put("kind", "item")
        put("threadId", thread)
        put("item", buildJsonObject {
            put("id", item)
            put("threadId", thread)
            put("seq", seq)
            put("kind", "error")
            put("state", "complete")
            put("text", text)
        })
    })

    fun publishStatus(thread: String, status: ThreadStatus) = publish(buildJsonObject {
        put("kind", "status")
        put("threadId", thread)
        put("status", RiverPilotJson.encodeToJsonElement(ThreadStatus.serializer(), status))
    })

    fun publishUnread(thread: String, unread: Boolean) = publish(buildJsonObject {
        put("kind", "thread")
        put("threadId", thread)
        put("thread", JsonObject(row(thread) + ("unread" to JsonPrimitive(unread))))
    })

    fun deliverQueued(thread: String, request: String) {
        val remaining = snapshot.getValue("queued").jsonArray.filterNot {
            it.jsonObject.getValue("threadId") == JsonPrimitive(thread) && it.jsonObject.getValue("id") == JsonPrimitive(request)
        }
        snapshot = JsonObject(snapshot + ("queued" to JsonArray(remaining)))
        publish(buildJsonObject {
            put("kind", "queue")
            put("threadId", thread)
            put("queued", JsonArray(remaining.filter { it.jsonObject.getValue("threadId") == JsonPrimitive(thread) }))
        })
    }

    fun removeThread(thread: String, announce: Boolean = true) {
        val deletion = RuntimeEvent("threadDeleted", thread, deleted = true)
        snapshot = SnapshotReducer.apply(snapshot.decode(), deletion).toJson().jsonObject
        if (announce) publish(deletion.toJson().jsonObject)
    }

    fun resolveRequest(id: String) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        val resolved = JsonObject(original.jsonObject + ("state" to JsonPrimitive("resolved")))
        snapshot = JsonObject(snapshot + ("items" to JsonArray(items.map { if (it == original) resolved else it })))
        publish(buildJsonObject {
            put("kind", "item")
            put("threadId", resolved.getValue("threadId"))
            put("item", resolved)
        })
    }

    /** The pending approval's text, as the computer first lists it. */
    val approvalText = snapshot.getValue("items").jsonArray.map { it.jsonObject }
        .first { it.getValue("kind").jsonPrimitive.content == "approval" }.getValue("text").jsonPrimitive.content

    /** Lists request `id` again with `text`, marked cut short at `textBytes` when that is given. */
    fun cutRequest(id: String, text: String, textBytes: Long?) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        val fields = original.jsonObject - "textBytes" + ("text" to JsonPrimitive(text))
        val item = JsonObject(if (textBytes == null) fields else fields + ("textBytes" to JsonPrimitive(textBytes)))
        snapshot = JsonObject(snapshot + ("items" to JsonArray(items.map { if (it == original) item else it })))
        publish(buildJsonObject {
            put("kind", "item")
            put("threadId", item.getValue("threadId"))
            put("item", item)
        })
    }

    /** Lists request `id` again with `text`, without telling the phone: it reads it at its next snapshot. */
    fun relist(id: String, text: String) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        val item = JsonObject(original.jsonObject - "textBytes" + ("text" to JsonPrimitive(text)))
        snapshot = JsonObject(snapshot + ("items" to JsonArray(items.map { if (it == original) item else it })))
    }

    /** Takes request `id` off the list and serves it, cut short, only on transcript pages. */
    fun listOnlyOnPages(id: String, text: String, textBytes: Long) {
        val items = snapshot.getValue("items").jsonArray
        val original = items.first { it.jsonObject.getValue("id").jsonPrimitive.content == id }
        pageOnly = JsonObject(original.jsonObject + ("text" to JsonPrimitive(text)) + ("textBytes" to JsonPrimitive(textBytes)))
        snapshot = JsonObject(snapshot + ("items" to JsonArray(items.filter { it != original })))
    }

    /** While set, this computer's snapshot answers wait for `releaseSnapshots`. */
    @Volatile var holdSnapshots = false
    private val heldSnapshots = ArrayDeque<JsonObject>()

    fun releaseSnapshots() {
        val held = synchronized(heldSnapshots) {
            holdSnapshots = false
            heldSnapshots.toList().also { heldSnapshots.clear() }
        }
        for (frame in held) {
            frames.trySend(buildJsonObject {
                put("type", "result")
                put("host", frame.getValue("host"))
                put("id", frame.getValue("id"))
                put("result", snapshotResult())
            }.toString()).getOrThrow()
        }
    }

    private fun snapshotResult(): JsonObject {
        val supported = snapshot.getValue("capabilities").jsonObject - "turns" - "items"
        val capabilities = if (commands) supported else supported - "commands"
        val titles = retiredTitle?.let { (id, title) -> mapOf("retiredTitles" to buildJsonObject { put(id, title) }) }.orEmpty()
        return JsonObject(snapshot + ("capabilities" to JsonObject(if (newThreads) capabilities else capabilities - "newThreads")) + titles)
    }

    @Volatile private var pageOnly: JsonObject? = null
    @Volatile var snapshotReads = 0
        private set

    fun failHeldNeeds() = answer(heldNeeds.remove(), "needs list unavailable")
    fun finishApproval() = answer(approvals.element())
    fun finishMark(error: String? = null) = answer(heldMarks.remove(), error)
    fun releaseTranscriptPage() {
        val (frame, result) = heldTranscriptPages.remove()
        frames.trySend(buildJsonObject {
            put("type", "result")
            put("host", id)
            put("id", frame.getValue("id"))
            put("result", result)
        }.toString()).getOrThrow()
    }

    private fun answer(frame: JsonObject, error: String? = null) {
        frames.trySend(buildJsonObject {
            put("type", if (error == null) "result" else "error")
            put("host", id)
            put("id", frame.getValue("id"))
            if (error == null) put("result", JsonObject(emptyMap())) else put("error", error)
        }.toString()).getOrThrow()
    }

    fun publishItem(thread: String, item: String, kind: String, text: String, seq: Int, at: String? = null, answers: String? = null) = publish(buildJsonObject {
        put("kind", "item")
        put("threadId", thread)
        put("item", buildJsonObject {
            put("id", item)
            put("threadId", thread)
            put("seq", seq)
            if (at != null) put("at", at)
            if (answers != null) put("answers", answers)
            put("kind", kind)
            put("display", "reply")
            put("state", "complete")
            put("text", text)
        })
    })

    override suspend fun send(text: String) {
        val frame = RiverPilotJson.parseToJsonElement(text).jsonObject
        val args = frame.getValue("args").jsonObject
        val result: JsonElement = when (frame.getValue("call").jsonPrimitive.content) {
            "snapshot" -> {
                if (holdSecondSnapshot && frame.getValue("host").jsonPrimitive.content != id) return
                if (frame.getValue("host").jsonPrimitive.content == id) {
                    synchronized(heldSnapshots) {
                        snapshotReads++
                        if (holdSnapshots) {
                            heldSnapshots.add(frame)
                            return
                        }
                    }
                }
                snapshotResult()
            }
            "transcript_page" -> {
                val page =
                    transcriptPages?.invoke(args) ?: buildJsonObject {
                        put("threadId", args.getValue("threadId"))
                        val listed = snapshot.getValue("items").jsonArray.filter { it.jsonObject.getValue("threadId") == args.getValue("threadId") }
                        val extra = pageOnly?.takeIf { it.getValue("threadId") == args.getValue("threadId") }
                        put("items", JsonArray(listed + listOfNotNull(extra)))
                    }
                if (holdTranscriptPages) {
                    heldTranscriptPages.add(frame to page)
                    return
                }
                page
            }
            "dashboard" -> buildJsonObject {
                if (holdSecondDashboard && frame.getValue("host").jsonPrimitive.content != id) return
                put("prs", JsonArray(listOf(buildJsonObject {
                    put("id", "pr-check")
                    put("url", "https://github.com/example/river-pilot/pull/12")
                    put("number", 12)
                    put("threadId", waitingThread)
                    put("threadTitle", waitingTitle)
                    put("title", prTitle)
                    put("checks", "passed")
                    put("reviewDecision", "APPROVED")
                    put("state", "open")
                    put("autoMerge", false)
                })))
                put("history", JsonArray(listOf(buildJsonObject {
                    put("id", "recent-result")
                    put("threadId", runningThread)
                    put("threadTitle", "River Pilot · Android")
                    put("at", java.time.Instant.now().toString())
                    put("kind", "outcome")
                    put("text", "# Reviewed\n> the\n- **Android**\n1. layout")
                })))
                put("totalPRs", 1)
                put("moreHistory", false)
                put("truncated", false)
            }
            "command" -> {
                check(commands)
                sends.add(frame)
                JsonObject(emptyMap())
            }
            "needs" -> {
                if (holdNeeds) {
                    heldNeeds.add(frame)
                    return
                }
                NeedsList(needs, needsTotal ?: needs.size).toJson()
            }
            "models" -> RiverPilotJson.parseToJsonElement(
                """{"models":[
                    {"id":"claude-opus-5","api":"messages","owner":"anthropic","efforts":["low","medium","high","xhigh"],"contextWindows":[200000,1000000]},
                    {"id":"gpt-6-astra","api":"responses","owner":"openai","efforts":["low","medium","high","xhigh"],"contextWindows":[400000,1000000]}
                ],"errors":[],"defaultModel":"gpt-6-astra","defaultEffort":"medium"}""",
            )
            "body" -> { bodyReads.add(frame); return }
            "read_image" -> {
                imageReads.add(args)
                buildJsonObject {
                    put("path", args.getValue("path"))
                    // A one-pixel PNG.
                    put("url", "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
                }
            }
            "act" -> {
                val action = args.getValue("action").jsonObject
                actions.add(action)
                val name = action.getValue("action").jsonPrimitive.content
                // What the host does about each, so the phone follows its events and not its own tap.
                when (name) {
                    "stop_all" -> return answer(frame, buildJsonObject { put("stopped", 1); put("paused", 1); put("failures", JsonArray(emptyList())) })
                    "resume_all" -> return answer(frame, buildJsonObject { put("resumed", 2); put("failures", JsonArray(emptyList())) })
                    "dismiss_alert" -> {
                        val alert = snapshot.getValue("items").jsonArray.map { it.jsonObject }.single { it.getValue("id") == action.getValue("item") }
                        publish(buildJsonObject {
                            put("kind", "item")
                            put("threadId", action.getValue("id"))
                            put("item", JsonObject(alert + ("state" to JsonPrimitive("resolved"))))
                        })
                    }
                    "dismiss_error" -> publishStatus(action.getValue("id").jsonPrimitive.content, ThreadStatus.Idle)
                    "set_model" -> publish(buildJsonObject {
                        val thread = action.getValue("id").jsonPrimitive.content
                        put("kind", "thread")
                        put("threadId", thread)
                        put("thread", JsonObject(row(thread) + action.filterKeys { it in setOf("model", "effort", "contextWindow") }))
                    })
                    "dismiss_need", "restore_need" -> publishNeeds(needs.map { if (it.id == action.getValue("need").jsonPrimitive.content) it.copy(dismissed = name == "dismiss_need") else it })
                    "complete_need" -> publishNeeds(needs.filterNot { it.id == action.getValue("need").jsonPrimitive.content })
                }
                when (name) {
                    "approve" -> {
                        approvals.add(frame)
                        return
                    }
                    "send" -> sends.add(frame)
                    "set_unread" -> {
                        val unread = action.getValue("unread").jsonPrimitive.boolean
                        readChanges.add(unread)
                        if (unread && holdMarkUnread) {
                            heldMarks.add(frame)
                            return
                        }
                        publishUnread(action.getValue("id").jsonPrimitive.content, unread)
                    }
                }
                JsonObject(emptyMap())
            }
            "create_thread" -> {
                check(newThreads)
                creations.add(frame)
                if (loseNextCreation) {
                    loseNextCreation = false
                    answer(frame, "the answer was lost")
                    return
                }
                val thread = buildJsonObject {
                    put("id", args.getValue("id"))
                    put("title", args.getValue("prompt"))
                    put("cwd", "")
                    put("model", "")
                    put("placement", "active")
                    put("position", 7)
                    put("status", "idle")
                    put("unread", false)
                }
                frames.send(buildJsonObject {
                    put("type", "event")
                    put("host", id)
                    put("event", "river-pilot-event")
                    put("payload", buildJsonObject {
                        put("kind", "thread")
                        put("threadId", args.getValue("id"))
                        put("thread", thread)
                    })
                }.toString())
                JsonObject(emptyMap())
            }
            "answer_question" -> {
                answers.add(frame)
                JsonObject(emptyMap())
            }
            else -> JsonObject(emptyMap())
        }
        answer(frame, result)
    }

    private suspend fun answer(frame: JsonObject, result: JsonElement) {
        frames.send(buildJsonObject {
            put("type", "result")
            put("host", frame.getValue("host"))
            put("id", frame.getValue("id"))
            put("result", result)
        }.toString())
    }
}
