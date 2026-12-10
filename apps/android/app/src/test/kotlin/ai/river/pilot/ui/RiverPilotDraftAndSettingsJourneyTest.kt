package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import android.app.Application
import android.graphics.Bitmap
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isRoot
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onLast
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import java.io.File
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class RiverPilotDraftAndSettingsJourneyTest : RiverPilotJourneyBase() {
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
        compose.waitUntil(10_000) {
            File(app.noBackupFilesDir, "river-pilot-drafts").walkTopDown().any {
                it.isFile && !it.name.endsWith(".tmp")
            }
        }
        compose.runOnIdle { model.showSettings = false }
        field.assertTextContains(prompt)
        val folder =
            File(
                File(app.noBackupFilesDir, "river-pilot-mobile"),
                java.util.UUID.nameUUIDFromBytes(url.toByteArray()).toString(),
            )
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
        recreateModel(MobileFixtureHost(true, null, commands = true))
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
            host.sends.size == 1 &&
                model.messageDraft(key).text.isEmpty() &&
                model.store.pending.value[key].isNullOrEmpty()
        }
        val action = host.sends.single().getValue("args").jsonObject.getValue("action").jsonObject
        assertEquals(request, action.getValue("request").jsonPrimitive.content)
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
            compose
                .onAllNodesWithText(app.getString(R.string.conversation_start_unconfirmed))
                .fetchSemanticsNodes()
                .isNotEmpty()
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
        assertEquals(
            1,
            host.creations.map { text(it.getValue("args").jsonObject, "id") }.toSet().size,
        )
    }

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
        val reopened =
            dismissedNewMessage(text) {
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
        val reopened =
            dismissedNewMessage(text) {
                // The scrim above the sheet: the sheet's dialog window, at its top edge.
                compose.onAllNodes(isRoot()).onLast().performTouchInput {
                    click(Offset(centerX, 1f))
                }
            }
        assertEquals(text, reopened)
        compose.onNodeWithTag("new-message-text").assertTextContains(text)
        assertTrue(newMessageDraftFile() != null)
    }

    @Test
    fun cancelClosesTheNewMessageSheetAndDiscardsItsDraft() {
        connect()
        val app = RuntimeEnvironment.getApplication() as Application
        val reopened =
            dismissedNewMessage("Discarded by Cancel") {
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
        val record =
            File(app.noBackupFilesDir, "river-pilot-drafts").walk().single {
                it.name == "new-message"
            }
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
        val directory =
            File(RuntimeEnvironment.getApplication().noBackupFilesDir, "river-pilot-mobile")
        val relayDirectory =
            File(directory, java.util.UUID.nameUUIDFromBytes(relay.url.toByteArray()).toString())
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
        assertEquals(
            prompt,
            host.sends
                .single()
                .getValue("args")
                .jsonObject
                .getValue("action")
                .jsonObject
                .getValue("prompt")
                .jsonPrimitive
                .content,
        )
    }

    @Test
    fun dashboardPausesInBackgroundAndRefreshesOnReturn() {
        val owner =
            object : LifecycleOwner {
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
        assertTrue(
            compose.onNodeWithTag("add-computer").getBoundsInRoot().top >=
                second.getBoundsInRoot().bottom
        )
        val preview =
            File(File("build/reports/settings").apply { mkdirs() }, "settings-android.png")
        preview.outputStream().use {
            compose
                .onRoot()
                .captureToImage()
                .asAndroidBitmap()
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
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
                model.store.hosts.value
                    .firstOrNull { it.id == key.host }
                    ?.thread(key.thread)
                    ?.status == value
            }
        }

        header.assertIsDisplayed().assertTextContains("Working · River Pilot")
        val requiredHeight =
            with(Density(compose.density.density, 2f)) { 22.sp.toPx() + 16.sp.toPx() }
        assertTrue(
            "The toolbar must show both scaled lines",
            header.fetchSemanticsNode().boundsInRoot.height + 2f >= requiredHeight,
        )
        recovery.assertDoesNotExist()
        status(ThreadStatus.Failed)
        header.assertTextContains("Stopped · River Pilot")
        recovery
            .assertIsDisplayed()
            .assertTextContains("This thread stopped before it finished")
            .assertTextContains("Send a message to pick up where it left off.")
        status(ThreadStatus.Disconnected)
        header.assertTextContains("Disconnected · River Pilot")
        recovery.assertIsDisplayed().assertTextContains("This thread lost its connection")
        status(ThreadStatus.Killed)
        header.assertTextContains("Stopped · River Pilot")
        recovery.assertDoesNotExist()
    }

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
        assertEquals(
            "queue" to "Then open the PR",
            text(later, "delivery") to text(later, "prompt"),
        )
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
    fun composerModelPillOpensModelSheetUpdatesLabelAndDisablesOffline() {
        connect()
        val key = open(host.runningThread)
        // Unfocused with an empty draft: collapsed single-row pill.
        compose.onNodeWithTag("composer-model").assertDoesNotExist()
        // Focusing the composer expands to two rows and reveals the inline model selector pill.
        compose.onNodeWithTag("composer").performClick()
        compose.waitForIdle()
        compose
            .onNodeWithTag("composer-model")
            .assertIsDisplayed()
            .assertIsEnabled()
            .assertTextEquals("Model")
            .performClick()
        waitFor("model-gpt-6-astra")
        val sheetBounds = compose.onNodeWithTag("model-sheet").assertIsDisplayed().getBoundsInRoot()
        val applyBounds = compose.onNodeWithTag("model-apply").assertIsDisplayed().getBoundsInRoot()
        assertTrue(
            "Apply button ($applyBounds) must stay inside the visible model sheet ($sheetBounds)",
            applyBounds.top >= sheetBounds.top && applyBounds.bottom <= sheetBounds.bottom + 1.dp,
        )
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
        compose.onNodeWithTag("composer").performClick()
        compose.waitForIdle()
        compose
            .onNodeWithTag("composer-model")
            .assertIsDisplayed()
            .assertTextEquals("claude-opus-5 · xhigh · 1M")

        // Going offline disables the pill while keeping the thread's current model visible.
        host.publishOffline()
        settled { model.store.host(key.host)?.online == false }
        compose
            .onNodeWithTag("composer-model")
            .assertIsDisplayed()
            .assertIsNotEnabled()
            .assertTextEquals("claude-opus-5 · xhigh · 1M")
    }

    @Test
    fun composerModelPillHidesWhileAnsweringDockedQuestion() {
        connect()
        open(host.waitingThread)
        compose.onNodeWithTag("docked-question").assertIsDisplayed()
        compose.onNodeWithTag("composer").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("composer-model").assertDoesNotExist()
        compose.runOnIdle { model.back() }
        compose.waitForIdle()
    }

    @Test
    fun needsYouSaysWhenAListWasCutForEachOfTwoMacsWithOneName() {
        connect()
        val name = model.store.hosts.value.single().name
        host.needsTotal = 250
        host.secondName = name
        host.publishNeeds(
            listOf(
                Need(
                    id = "action",
                    kind = "decision",
                    title = "Rotate the staging key",
                    threadId = host.waitingThread,
                    threadTitle = host.waitingTitle,
                    since = "2026-10-19T17:00:00.000Z",
                    version = "v1",
                    declaredKind = "action",
                )
            )
        )
        host.publishMacs(includeSecond = true)
        settled {
            model.store.hosts.value.size == 2 &&
                model.store.hosts.value.all { model.store.needs.value[it.id]?.total == 250 }
        }
        assertEquals(listOf(name, name), model.store.hosts.value.map { it.name })
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("needs-inbox").performClick()
        // Each computer says so for itself; the list tells them apart by ID, not by the name they
        // share.
        compose
            .onNode(hasScrollToNodeAction())
            .performScrollToNode(hasText("$name has 250 items; the first 1 are shown."))
        // The notices end the list: bring the last of it into view.
        compose.onNode(hasScrollToNodeAction()).performTouchInput { swipeUp() }
        compose.waitForIdle()
        assertEquals(2, compose.onAllNodesWithTag("needs-cut").fetchSemanticsNodes().size)
    }

    @Test
    fun aQueuedMessageIsEditedOnTheHostThatHoldsIt() {
        connect()
        val key = open(host.runningThread)
        val queued =
            checkNotNull(
                model.store.host(key.host)?.snapshot?.queued?.single { it.threadId == key.thread }
            )
        compose.onNodeWithTag("edit-queued-${queued.id}").performScrollTo().performClick()
        compose.onNodeWithTag("queued-editor").assertTextContains(queued.prompt)
        compose
            .onNodeWithTag("queued-editor")
            .performTextReplacement("Add a settings screen and a test")
        compose.onNodeWithTag("save-queued").performScrollTo().performClick()
        settled { edits().size == 2 }
        val (opened, saved) = edits()
        assertEquals("true" to null, text(opened, "editing") to opened["prompt"])
        assertEquals(
            listOf(queued.id, "Add a settings screen and a test", "false"),
            listOf("request", "prompt", "editing").map { text(saved, it) },
        )
        waitFor("queued-editor", present = false)
        // Saved, the message is released already: leaving the thread owes the computer nothing
        // more.
        compose.runOnIdle { model.back() }
        compose.waitForIdle()
        ShadowLooper.idleMainLooper()
        assertEquals(2, edits().size)
    }

    @Test
    fun leavingAnOpenEditorReleasesTheMessageAndKeepsTheText() {
        connect()
        val key = open(host.runningThread)
        val queued =
            checkNotNull(
                model.store.host(key.host)?.snapshot?.queued?.single { it.threadId == key.thread }
            )
        compose.onNodeWithTag("edit-queued-${queued.id}").performScrollTo().performClick()
        compose.onNodeWithTag("queued-editor").performTextReplacement("Half a thought")
        settled { edits().size == 1 }
        // The computer must not keep holding a message nobody is editing.
        compose.runOnIdle { model.back() }
        settled { edits().size == 2 }
        val released = edits().last()
        assertEquals(
            listOf(queued.id, "false"),
            listOf("request", "editing").map { text(released, it) },
        )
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
        val message =
            checkNotNull(
                model.store.host(key.host)?.snapshot?.queued?.single { it.threadId == key.thread }
            )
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
        settled {
            model.store.host(key.host)?.snapshot?.queued?.none { it.id == message.id } == true
        }
        open(key.thread)
        val recovered = "recovered-queued-${message.id}"
        waitFor(recovered)
        compose.onNodeWithTag("composer").assertTextContains(composerText)
        assertTrue(host.sends.isEmpty())

        // A fresh process starts directly in Settings, without opening the previous queue row.
        val app = RuntimeEnvironment.getApplication() as Application
        restartInSettings(
            MobileFixtureHost(true, null).also { it.deliverQueued(key.thread, message.id) }
        )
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
        val attachment =
            Attachment("/attachments/review.pdf", "Review notes.pdf", "application/pdf")
        compose.onNodeWithTag("composer").performTextReplacement(text)
        compose.runOnIdle {
            draft.attachments = listOf(attachment)
            model.back()
        }
        settled { !draft.retainingText }
        host.removeThread(key.thread)
        settled { model.store.host(key.host)?.thread(key.thread) == null }

        // After a cold start the computer omits the deleted thread and does not replay its
        // deletion.
        restartInSettings(
            MobileFixtureHost(true, null).also { it.removeThread(key.thread, announce = false) }
        )
        val recovered = "recovered-thread-${key.thread}"
        waitFor(recovered)
        compose.onNodeWithTag(recovered).performScrollTo().performClick()
        settled { compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithText(attachment.name).assertIsDisplayed()
        compose.onNodeWithTag("copy-recovered-thread-${key.thread}").performClick()
        val app = RuntimeEnvironment.getApplication() as Application
        assertEquals(
            text,
            app.getSystemService(android.content.ClipboardManager::class.java)
                .primaryClip
                ?.getItemAt(0)
                ?.text
                ?.toString(),
        )
        compose.onNodeWithTag(recovered).performScrollTo().performClick()
        settled { compose.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithTag("discard-recovered-thread-${key.thread}").performClick()
        waitFor(recovered, present = false)
        assertTrue(host.sends.isEmpty())
    }
}
