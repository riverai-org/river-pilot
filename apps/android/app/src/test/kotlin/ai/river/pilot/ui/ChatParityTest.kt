package ai.river.pilot.ui

import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ToolCall
import ai.river.pilot.kit.TranscriptEntry
import ai.river.pilot.kit.TurnReading
import ai.river.pilot.kit.WorkSummary
import ai.river.pilot.kit.toJson
import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.graphics.Bitmap
import android.net.Uri
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CompletableDeferred
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ChatParityTest : RiverPilotJourneyBase() {
    private val clipboard
        get() = RuntimeEnvironment.getApplication().getSystemService(ClipboardManager::class.java)

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun explainSendsOnlyTheShownQuestionAndPreservesBothDraftAndDismissal() {
        val followUp = "Which approach should ship? ".repeat(24)
        connect(followUpQuestion = followUp)
        val key = open(host.waitingThread)
        compose.onNodeWithTag("option-Roots").performClick()
        compose.onNodeWithTag("next").performClick()
        compose.onNodeWithTag("read-question").performScrollTo().performClick()
        val inSheet = hasAnyAncestor(hasTestTag("expanded-question"))
        val draft = "Keep this private until I submit"
        compose
            .onNode(hasTestTag("answer-text-q2") and inSheet)
            .performScrollTo()
            .performTextInput(draft)
        compose.onNode(hasTestTag("explain") and inSheet).performClick().assertIsNotEnabled()
        settled { host.sends.isNotEmpty() }
        val frame = host.sends.single()
        val action = frame.getValue("args").jsonObject.getValue("action").jsonObject
        assertEquals(key.host, text(frame, "host"))
        assertEquals(key.thread, text(action, "id"))
        assertEquals("queue", text(action, "delivery"))
        assertTrue(text(action, "prompt").contains(followUp))
        assertTrue(!text(action, "prompt").contains(draft))
        assertTrue(host.answers.isEmpty())
        compose.onNodeWithTag("close-question-sheet").performClick()
        compose.onNodeWithTag("explain").assertIsNotEnabled()
        compose.onNodeWithTag("dismiss").assertIsEnabled()
        compose.onNodeWithTag("answer-text-q2").assertTextContains(draft)
        compose.onNodeWithContentDescription("Question 1 of 2").performClick()
        compose.onNodeWithTag("option-Roots").assertIsSelected()
        compose.onNodeWithTag("explain").assertIsEnabled()
        host.publishOffline()
        settled { model.store.host(key.host)?.online != true }
        compose.onNodeWithTag("explain").assertIsNotEnabled()
    }

    @Test
    fun commandAcknowledgmentKeepsExplainDisabledBeforeTheChatEcho() {
        connect(commands = true)
        val key = open(host.waitingThread)
        compose.onNodeWithTag("explain").performClick()
        settled { host.sends.size == 1 && model.store.pending.value[key].isNullOrEmpty() }
        compose.onNodeWithTag("explain").assertIsNotEnabled()
        compose.runOnIdle { model.back() }
        open(host.waitingThread)
        compose.onNodeWithTag("explain").assertIsNotEnabled()
        assertEquals(1, host.sends.size)
    }

    @Test
    fun discardingAnExplanationLetsTheUserRequestItAgain() {
        connect()
        val key = open(host.waitingThread)
        compose.onNodeWithTag("explain").performClick().assertIsNotEnabled()
        settled { host.sends.size == 1 }
        compose.runOnIdle {
            val pending = model.store.pending.value.getValue(key).single()
            model.store.discardPending(key, pending.id)
        }
        compose.onNodeWithTag("explain").assertIsEnabled().performClick()
        settled { host.sends.size == 2 }
        assertTrue(host.answers.isEmpty())
    }

    @Test
    fun headingNamesTheComputerWhenThereIsMoreThanOne() {
        connect()
        val key = open(host.runningThread)
        val heading = compose.onNodeWithTag("thread-heading")
        heading.assertTextContains("Waiting on 1 tool · River Pilot")
        val computer = checkNotNull(model.store.host(key.host)).name
        host.publishMacs(includeSecond = true)
        settled { model.store.hosts.value.size == 2 }
        heading.assertTextContains("Waiting on 1 tool · $computer · River Pilot")
    }

    @Test
    fun compactHistoryRetainsElapsedTimeWithoutInventingToolCounts() {
        val start =
            Item(
                "start",
                1,
                "thread",
                ItemKind.User,
                "",
                ItemState.Complete,
                at = "2026-01-01T00:00:00Z",
            )
        val reply =
            start.copy(
                id = "reply",
                seq = 3,
                kind = ItemKind.Assistant,
                at = "2026-01-01T00:02:00Z",
            )
        val work = TranscriptEntry.Work("run", listOf("run"), false)
        val entries = listOf(TranscriptEntry.Message(start), work, TranscriptEntry.Message(reply))
        for (summary in listOf(WorkSummary(2, 1), WorkSummary(2, 7, lastTool = "bash"))) {
            val run = start.copy(id = "run", seq = 2, kind = ItemKind.Tool, work = summary)
            val totals =
                TurnReading.turnTotals(
                    entries,
                    mapOf(work.id to TurnReading.WorkActivity(listOf(run))),
                    false,
                )
            assertEquals("2 min.", totals.getValue(reply.id).label)
        }
    }

    @Test
    fun runningBetweenStepsShowsActivityInTheHeaderWithoutAnotherChatRow() {
        connect()
        val idle =
            checkNotNull(model.store.host(host.id)?.snapshot).threads.single {
                it.status == ThreadStatus.Idle
            }
        val key = open(idle.id)
        host.publishStatus(key.thread, ThreadStatus.Running)
        host.publishItem(key.thread, "prompt", "user", "Run a sample", 100)
        settled { model.store.transcript(key).items.lastOrNull()?.id == "prompt" }
        compose
            .onNodeWithTag("thread-heading")
            .assertIsDisplayed()
            .assertTextContains("Working", substring = true)
        compose.onNodeWithTag("stop").assertIsDisplayed().assertIsEnabled()
        compose.onNodeWithText("Run a sample").assertIsDisplayed()
        compose.onNodeWithText("Working…").assertDoesNotExist()
        host.publishItem(key.thread, "reply", "assistant", "Sample ready", 101)
        waitFor("assistant-reply")
        compose.onNodeWithTag("assistant-reply").assertIsDisplayed()
    }

    @Test
    fun collapsedWorkNamesOnlyTheRunningActivityAndKeepsDurationAndCount() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "start", "user", "Run a sample", 100)
        val command = "python sweep.py --warmup 2000"
        val step =
            Item(
                id = "sweep",
                seq = 101L,
                threadId = key.thread,
                kind = ItemKind.Tool,
                text = "",
                state = ItemState.Running,
                at = "2025-01-01T00:00:00Z",
                tool =
                    ToolCall(
                        "bash",
                        buildJsonObject { put("command", command) },
                        outputBytes = 4096,
                    ),
            )
        host.publishToolHeader(step)
        waitFor("work-sweep")
        val active = compose.onNodeWithTag("work-current-work-sweep", useUnmergedTree = true)
        active.assertIsDisplayed().assertTextContains(command)
        val summary = compose.onNodeWithTag("work-summary-work-sweep", useUnmergedTree = true)
        summary
            .assertTextContains("so far", substring = true)
            .assertTextContains("ran 1 command", substring = true)
        host.publishToolHeader(
            step.copy(state = ItemState.Complete, doneAt = "2025-01-01T00:02:00Z")
        )
        host.publishItem(key.thread, "finished", "assistant", "Complete", 102)
        waitFor("assistant-finished")
        active.assertDoesNotExist()
        summary.assertTextContains("Worked 2 min. · ran 1 command")
        assertTrue(host.bodyReads.isEmpty())
    }

    @Test
    fun firstTranscriptRowStartsAtTheContentEdgeBelowNavigation() {
        compose.setContent {
            RiverPilotTheme {
                DetailScaffold(onBack = {}, title = {}, actions = {}) {
                    TranscriptViewport(
                        Modifier.weight(1f),
                        Modifier,
                        rememberLazyListState(),
                        false,
                        {},
                        {},
                    ) {
                        item { Box(Modifier.width(100.dp).height(40.dp).testTag("first-row")) }
                    }
                }
            }
        }
        val back = compose.onNodeWithTag("back").getUnclippedBoundsInRoot()
        val first = compose.onNodeWithTag("first-row").getUnclippedBoundsInRoot()
        assertEquals((back.top + back.bottom) / 2 + 32.dp, first.top)
    }

    @Test
    fun compactHeadersKeepDistinctFullSizeTapTargets() {
        connect()
        fun target(tag: String) =
            compose.onNodeWithTag(tag).assertIsDisplayed().getUnclippedBoundsInRoot().also {
                assertTrue("$tag width: $it", it.right - it.left >= 48.dp)
                assertTrue("$tag height: $it", it.bottom - it.top >= 48.dp)
            }
        val computer = target("settings")
        val options = target("sidebar-options")
        assertTrue(computer.right <= options.left)
        open(host.runningThread)
        val back = target("back")
        val search = target("find-in-thread")
        val menu = target("thread-menu")
        assertTrue(back.right <= search.left)
        assertEquals(search.right, menu.left)
    }

    @Test
    fun olderHostsKeepPlacementInTheListAndSettingsInChat() {
        connect()
        open(host.runningThread)
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("chat-placement-Backlog").assertDoesNotExist()
        compose.onNodeWithTag("chat-placement-Retired").assertDoesNotExist()
        compose.onNodeWithTag("thread-model").assertIsEnabled()
        compose.onNodeWithText("Settings").performClick()
        settled { model.showSettings }
    }

    private fun openWithPlacementUndo(fromBacklog: Boolean = false): ThreadKey {
        connect(commands = true)
        if (fromBacklog) {
            compose.onNodeWithTag("sidebar-options").performClick()
            compose.onNodeWithText("Backlog").performClick()
        }
        val key = open(host.runningThread)
        val row = checkNotNull(model.store.host(key.host)?.thread(key.thread))
        host.snapshotOverride = { owner, base ->
            val caps =
                base.getValue("capabilities").jsonObject +
                    ("placementUndo" to JsonPrimitive(owner == key.host))
            JsonObject(base + ("capabilities" to JsonObject(caps)))
        }
        host.replyToCommand = { owner, args ->
            check(owner == key.host)
            val action = args.getValue("action").jsonObject
            val placement = action["placement"] ?: Placement.Active.toJson()
            val result = JsonObject(row.toJson().jsonObject + ("placement" to placement))
            host.publishThread(row.id, result)
            result
        }
        resynced(key)
        return key
    }

    @Test
    fun chatMovesWaitForTheAttachmentToReachTheDraft() {
        val key = openWithPlacementUndo()
        val row = checkNotNull(model.store.host(key.host)?.thread(key.thread))
        host.publishThread(row.id, row.copy(status = ThreadStatus.Idle).toJson().jsonObject)
        settled { model.store.host(key.host)?.thread(key.thread)?.status == ThreadStatus.Idle }
        val source =
            Robolectric.setupContentProvider(
                ChatImagePasteTest.ImageProvider::class.java,
                "test.clip",
            )
        val app = RuntimeEnvironment.getApplication()
        source.image = java.io.File.createTempFile("test", ".png", app.cacheDir)
        source.image.outputStream().use {
            Bitmap.createBitmap(20, 20, Bitmap.Config.ARGB_8888)
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        clipboard.setPrimaryClip(
            ClipData.newUri(
                app.contentResolver,
                "image",
                Uri.parse("content://test.clip/screen.png"),
            )
        )
        val started = CompletableDeferred<Unit>()
        val release = CompletableDeferred<Unit>()
        host.replyToCall = { _, call, _ ->
            if (call != "save_attachment") null
            else {
                started.complete(Unit)
                release.await()
                buildJsonObject {
                    put("path", "/saved/image")
                    put("name", "screen.png")
                    put("mediaType", "image/png")
                }
            }
        }
        try {
            compose.onNodeWithTag("attach").performClick()
            compose.onNodeWithTag("paste-image").performClick()
            settled { started.isCompleted }
            compose.onNodeWithTag("thread-menu").performClick()
            compose.onNodeWithTag("chat-placement-Backlog").assertIsNotEnabled()
            compose.onNodeWithTag("chat-placement-Retired").assertIsNotEnabled()
        } finally {
            release.complete(Unit)
            source.image.delete()
        }
        settled { model.messageDraft(key).attachments.isNotEmpty() }
        compose.onNodeWithTag("chat-placement-Backlog").assertIsEnabled()
        compose.onNodeWithTag("chat-placement-Retired").assertIsEnabled()
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun refusedChatMoveReportsTheThreadOutsideTheCurrentListAndOffersNoUndo() {
        val key = openWithPlacementUndo(fromBacklog = true)
        val title = checkNotNull(model.store.host(key.host)?.thread(key.thread)).title
        host.replyToCommand = { _, _ -> buildJsonObject { put("placementRefused", true) } }
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("chat-placement-Backlog").performClick()
        settled { model.store.placementUndo.errors.value.isNotEmpty() }
        assertTrue(model.store.placementUndo.errors.value.single().contains(title))
        compose.onNodeWithText("OK").performClick()
        compose.onNodeWithTag("thread-${key.thread}").assertDoesNotExist()
        compose.onNodeWithTag("placement-bar").assertDoesNotExist()
        assertTrue(model.store.placementUndo.moves.value.isEmpty())
    }

    @Test
    fun chatRetireRefusesAnUnsentDraftBeforeCallingTheHost() {
        val key = openWithPlacementUndo()
        val row = checkNotNull(model.store.host(key.host)?.thread(key.thread))
        host.publishThread(row.id, row.copy(status = ThreadStatus.Idle).toJson().jsonObject)
        settled { model.store.host(key.host)?.thread(key.thread)?.status == ThreadStatus.Idle }
        compose.onNodeWithTag("composer").performTextInput("Still editing")
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("chat-placement-Retired").performScrollTo().performClick()
        settled { model.store.placementUndo.errors.value.isNotEmpty() }
        compose.onNodeWithText("unsent message", substring = true).assertIsDisplayed()
        assertNull(host.acted("place_with_undo"))
        assertNull(host.acted("set_placement"))
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun movingFromChatUsesTheOwnersUndoAndCannotRetireRunningWork() {
        val key = openWithPlacementUndo()
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithTag("chat-placement-Retired").assertIsNotEnabled()
        compose.onNodeWithTag("chat-placement-Backlog").performClick()
        waitFor("placement-bar")
        settled { model.store.host(key.host)?.thread(key.thread)?.placement == Placement.Backlog }
        assertNull(model.route)
        compose.onNodeWithText("Undo").performClick()
        settled { model.store.host(key.host)?.thread(key.thread)?.placement == Placement.Active }
        val actions =
            host.sends.map { it.getValue("args").jsonObject.getValue("action").jsonObject }
        assertEquals(
            listOf("place_with_undo", "undo_placement"),
            actions.map { text(it, "action") },
        )
        assertTrue(actions.all { text(it, "id") == key.thread })
        assertEquals(actions.first()["token"], actions.last()["token"])
        assertNull(host.acted("set_placement"))
    }

    @Test
    fun attachWithoutAnImageOffersPhotosAndFilesBeforeLaunchingTheMultiContentPicker() {
        connect()
        open(host.runningThread)
        clipboard.setPrimaryClip(ClipData.newPlainText("note", "text"))
        compose.onNodeWithTag("attach").performClick()
        compose.onNodeWithTag("paste-image").assertDoesNotExist()
        compose.onNodeWithTag("attach-photos").assertIsDisplayed()
        assertNull(shadowOf(RuntimeEnvironment.getApplication()).nextStartedActivity)
        compose.onNodeWithTag("attach-files").performClick()
        val intent = shadowOf(RuntimeEnvironment.getApplication()).nextStartedActivity
        assertEquals(Intent.ACTION_GET_CONTENT, intent.action)
        assertEquals("*/*", intent.type)
        assertTrue(intent.getBooleanExtra(Intent.EXTRA_ALLOW_MULTIPLE, false))
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun forceStopWithoutToolsIsStillSeparate() {
        connect()
        val key = open(host.runningThread)
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithTag("force-stop").performClick()
        compose.onNodeWithTag("kill-thread-and-tools").assertIsEnabled()
        compose.onNodeWithTag("kill-thread").performClick()
        assertEquals(key.thread, text(acted("kill_thread"), "id"))
        assertNull(host.acted("kill_thread_and_tools"))
    }

    @Test
    fun folderSearchFindsOlderExactNamesBeforeNewerPathMatches() {
        val recent =
            listOf("/a/web-admin", "/web/other") +
                List(15) { "/a/project$it" } +
                listOf("/b/web/", "C:\\dev\\Web")
        assertEquals(recent.take(12), recentFolderMatches(recent, ""))
        assertEquals(
            listOf("/b/web/", "C:\\dev\\Web", "/a/web-admin", "/web/other"),
            recentFolderMatches(recent, " WEB "),
        )
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun folderSearchSelectsTheOriginalPathForTheNewDraft() {
        connect()
        val path = model.store.host(host.id)!!.thread(host.waitingThread)!!.cwd
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        compose.onNodeWithTag("new-thread-folder").performScrollTo().performClick()
        val search = compose.onNodeWithTag("recent-folder-search")
        search.performTextInput("not-a-real-folder")
        compose.onNodeWithText("No matching recent folders").assertIsDisplayed()
        search.performTextReplacement(path.substringAfterLast('/').uppercase())
        compose.onNodeWithText(path).performClick()
        assertEquals(path, model.messageDraft(null).creation?.cwd)
        assertTrue(host.creations.isEmpty())
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun wrappingAndFullScreenKeepTheOriginalCodeForCopy() {
        val line = "val answer = " + "1234567890".repeat(6) + "\n\n    println(answer)"
        compose.setContent {
            RiverPilotTheme { MarkdownView("```kotlin\n$line\n```", Modifier.width(260.dp)) }
        }
        val code = compose.onNodeWithText(line)
        val height = code.getUnclippedBoundsInRoot().let { it.bottom - it.top }
        compose.onNodeWithContentDescription("Wrap").performClick()
        assertTrue(code.getUnclippedBoundsInRoot().let { it.bottom - it.top } > height)
        compose.onNodeWithContentDescription("Expand").performClick()
        val reader = hasAnyAncestor(hasTestTag("expanded-code"))
        compose.onNode(hasText(line) and reader).assertIsDisplayed()
        compose.onNode(hasContentDescription("Copy") and reader).performClick()
        assertEquals(line, clipboard.primaryClip?.getItemAt(0)?.text.toString())
        compose.onNode(hasContentDescription("Unwrap") and reader).performClick()
        compose.onNode(hasContentDescription("Close code") and reader).performClick()
        compose.onNodeWithTag("expanded-code").assertDoesNotExist()
        assertEquals(height, code.getUnclippedBoundsInRoot().let { it.bottom - it.top })
    }

    @Test
    fun clipboardChangesBeforePasteCannotTurnTextIntoAnAttachment() {
        connect()
        val key = open(host.runningThread)
        val uri = Uri.parse("content://test.paste/preview.png")
        clipboard.setPrimaryClip(ClipData("photo", arrayOf("image/png"), ClipData.Item(uri)))
        compose.onNodeWithTag("paste-image").assertDoesNotExist()
        compose.onNodeWithTag("attach").performClick()
        clipboard.setPrimaryClip(ClipData.newPlainText("text", uri.toString()))
        compose.onNodeWithTag("paste-image").performClick()
        compose.onNodeWithTag("attach-status").assertIsDisplayed()
        assertTrue(model.messageDraft(key).attachments.isEmpty())
        assertTrue(host.sends.isEmpty())
    }
}
