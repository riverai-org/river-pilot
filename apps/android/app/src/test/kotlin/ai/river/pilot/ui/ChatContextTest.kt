package ai.river.pilot.ui

import ai.river.pilot.kit.Answer
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.DocProgress
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.PlanSummary
import ai.river.pilot.kit.ToolCall
import android.app.Application
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.text.contextmenu.data.TextContextMenuItem
import androidx.compose.foundation.text.contextmenu.data.TextContextMenuSession
import androidx.compose.foundation.text.contextmenu.provider.LocalTextContextMenuToolbarProvider
import androidx.compose.foundation.text.contextmenu.provider.TextContextMenuDataProvider
import androidx.compose.foundation.text.contextmenu.provider.TextContextMenuProvider
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertContentDescriptionContains
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTouchInput
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ChatContextTest : RiverPilotJourneyBase() {
    @Test
    fun quoteDoesNotSplitEmoji() {
        val prefix = "a".repeat(1199) + "🌍"
        assertEquals("_Source_\n> $prefix…\n\n", appendQuote("", prefix + "b", "_Source_"))
    }

    // Robolectric has no backing surface for the system selection magnifier on API 28+.
    @Config(sdk = [27])
    @Test
    fun longPressPreservesCopyAndOffersQuoteInTheSelectionMenu() {
        var entries = emptyList<TextContextMenuItem>()
        val toolbar =
            object : TextContextMenuProvider {
                override suspend fun showTextContextMenu(
                    dataProvider: TextContextMenuDataProvider
                ) {
                    entries = dataProvider.data().components.filterIsInstance<TextContextMenuItem>()
                }
            }
        val message =
            Item(
                id = "msg",
                threadId = "t",
                kind = ItemKind.User,
                text = "Example",
                state = ItemState.Complete,
            )
        var quoted = ""
        compose.setContent {
            CompositionLocalProvider(LocalTextContextMenuToolbarProvider provides toolbar) {
                Column(
                    Modifier.messageActions(message, null) { text, header ->
                        quoted = appendQuote("", text, header)
                    }
                ) {
                    SelectionContainer { Text(message.text) }
                }
            }
        }
        compose.onNodeWithText(message.text).performTouchInput { longClick() }
        settled { entries.isNotEmpty() }
        assertTrue(entries.any { it.label == "Copy" })
        assertTrue(entries.any { it.label == "Copy message" })
        val action = entries.single { it.label == "Quote in chat" }
        var closed = false
        action.onClick(
            object : TextContextMenuSession {
                override fun close() {
                    closed = true
                }
            }
        )
        assertTrue(closed)
        assertEquals("_From Your message:_\n> Example\n\n", quoted)
    }

    @Test
    fun quotingWithAPendingQuestionOnlyAppendsToTheLiveUnsentDraft() {
        connect()
        val key = open(host.waitingThread)
        val question =
            model.store.host(key.host)!!.snapshot!!.items.single {
                it.threadId == key.thread && it.kind == ItemKind.Question
            }
        val id = question.request!!.questions!!.single().id
        val pending = Answer(text = "private answer")
        val files = listOf(Attachment("example.txt", "example.txt", "text/plain"))
        host.publishItem(key.thread, "quoted", "assistant", "First\nSecond", 104)
        waitFor("message-quoted")
        compose.onNodeWithTag("find-in-thread").performClick()
        waitFor("find-field")
        val quote =
            compose
                .onNodeWithTag("message-quoted")
                .fetchSemanticsNode()
                .config[SemanticsActions.CustomActions]
                .single { it.label == "Quote in chat" }
        compose.runOnIdle {
            model.drafts.set(key.host, question, id, pending)
            model.messageDraft(key).replace("newer draft", files)
            assertTrue(quote.action())
        }
        compose.waitForIdle()
        assertEquals(
            "newer draft\n\n_From Assistant:_\n> First\n> Second\n\n",
            model.messageDraft(key).text,
        )
        assertEquals(
            pending,
            model.drafts.drafts.value[model.drafts.key(key.host, question)]?.answers?.get(id),
        )
        assertEquals(files, model.messageDraft(key).attachments)
        compose.onNodeWithTag("find-field").assertDoesNotExist()
        compose.onNodeWithTag("docked-question").assertDoesNotExist()
        compose.onNodeWithTag("composer").assertTextContains(model.messageDraft(key).text)
        compose.onNodeWithTag("request-toggle-${question.id}").performClick()
        compose.onNodeWithTag("answer-text-$id").assertDoesNotExist()
        compose.onNodeWithTag("composer").assertTextContains(pending.text)
        compose.onNodeWithTag("remove-attachment").assertDoesNotExist()
        compose.onNodeWithTag("request-toggle-${question.id}").performClick()
        compose.onNodeWithTag("composer").assertTextContains(model.messageDraft(key).text)
        compose.onNodeWithTag("remove-attachment").assertIsDisplayed()
        assertTrue(host.sends.isEmpty() && host.answers.isEmpty())
    }

    @Test
    fun chipsRouteIndependentlyAndIgnoreOtherThreadsAndFinishedPlans() {
        val plan =
            PlanSummary("p", "App", threadId = "t", tasks = DocProgress(2, 5), at = "2026-01-02")
        val irrelevant =
            listOf(
                plan.copy(threadId = "u"),
                plan.copy(state = "completed"),
                plan.copy(state = "done"),
                plan.copy(tasks = null),
                plan.copy(tasks = DocProgress(0, 0)),
            )
        assertNull(activePlan("t", irrelevant))
        val active = activePlan("t", irrelevant + plan.copy(id = "old", at = "2026-01-01") + plan)
        val pr =
            DashboardPR(
                id = "pr",
                threadId = "t",
                threadTitle = "T",
                title = "Fix",
                state = "open",
                autoMerge = false,
                url = "https://github.com/example/app/pull/11",
                number = 11,
                checks = "pending",
            )
        var selected = ""
        compose.setContent {
            RiverPilotTheme {
                ThreadChips(
                    active,
                    listOf(pr),
                    { selected = it },
                    { selected = pr.url },
                    live = true,
                )
            }
        }
        compose
            .onNodeWithTag("thread-plan-chip")
            .assertContentDescriptionContains("2 of 5", substring = true)
            .performClick()
        assertEquals("p", selected)
        compose
            .onNodeWithTag("thread-pr")
            .assertContentDescriptionContains("Checks running", substring = true)
            .performClick()
        assertEquals(pr.url, selected)
    }

    @Test
    fun longRunsKeepOnlyRecentStepsInlineButOpenTheWholeSheet() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "start", "user", "Run checks", 100)
        repeat(16) { index ->
            host.publishToolHeader(
                Item(
                    id = "cmd-$index",
                    seq = 101L + index,
                    threadId = key.thread,
                    kind = ItemKind.Tool,
                    state = ItemState.Complete,
                    text = "",
                    tool =
                        ToolCall(
                            "shell",
                            buildJsonObject { put("command", "check $index") },
                            outputBytes = 3000,
                        ),
                )
            )
        }
        host.publishItem(key.thread, "end", "assistant", "Finished", 117)
        waitFor("assistant-end")
        compose.onNodeWithTag("work-cmd-0").performClick()
        compose.onNodeWithTag("inline-tool-cmd-0").assertDoesNotExist()
        compose.onNodeWithTag("inline-tool-cmd-15").assertExists()
        compose.onNodeWithText("Show all steps").performClick()
        compose.onNodeWithTag("work-detail-cmd-0").assertIsDisplayed()
        assertTrue(host.bodyReads.isEmpty())
    }

    @Test
    fun inlineEditKeepsPositionAndOnlyReadsOutputOnRequest() {
        connect()
        val key = open(host.runningThread)
        host.publishItem(key.thread, "request", "user", "Change it", 100)
        host.publishToolHeader(
            Item(
                id = "edit",
                seq = 101,
                threadId = key.thread,
                kind = ItemKind.Tool,
                state = ItemState.Complete,
                text = "",
                tool =
                    ToolCall(
                        "edit_file",
                        buildJsonObject {
                            put("path", "sample.kt")
                            put("old_string", "before")
                            put("new_string", "after")
                        },
                        outputBytes = 6,
                    ),
            )
        )
        host.publishItem(key.thread, "reply", "assistant", "Done", 102)
        waitFor("assistant-reply")
        val work = compose.onNodeWithTag("work-edit")
        val detail = compose.onNodeWithTag("inline-tool-edit")
        detail.assertDoesNotExist()
        work.performClick()
        compose.onNodeWithText("Collapse work").assertDoesNotExist()
        work.performClick()
        detail.assertDoesNotExist()
        host.publishItem(key.thread, "reply", "assistant", "Continued\n\n".repeat(12), 102)
        settled { model.store.transcript(key).items.last().text.length > 100 }
        compose.onNodeWithTag("jump-to-latest").assertDoesNotExist()
        val top = work.getBoundsInRoot().top
        work.performClick()
        compose.onNodeWithText("− before\n+ after").assertIsDisplayed()
        compose.onNodeWithContentDescription("Wrap").performClick()
        compose.onNodeWithTag("work-expand").performClick()
        compose.onNodeWithTag("work-full-diff").assertIsDisplayed()
        compose.onNodeWithContentDescription("Close code").performClick()
        compose.onNodeWithTag("work-full-diff").assertDoesNotExist()
        compose.onNodeWithContentDescription("Unwrap").assertIsDisplayed()
        detail.assertIsDisplayed().assertTextContains("sample.kt")
        detail.performClick()
        compose.onNodeWithText("− before\n+ after").assertDoesNotExist()
        detail.performClick()
        compose.onNodeWithText("− before\n+ after").assertIsDisplayed()
        assertTrue(host.bodyReads.isEmpty())
        host.publishItem(key.thread, "reply", "assistant", "More\n\n".repeat(100), 102)
        settled { model.store.transcript(key).items.last().text.length > 200 }
        assertEquals(top, work.getBoundsInRoot().top)
        compose.onNodeWithTag("rest-output-edit").performScrollTo().performClick()
        settled { host.bodyReads.size == 1 }
        host.finishBody("abcdef", next = null)
        waitFor("rest-output-edit", present = false)
        compose.onNodeWithText("abcdef").assertExists()
        work.performScrollTo().performClick()
        detail.assertDoesNotExist()
        host.publishItem(key.thread, "reply", "assistant", "Further\n\n".repeat(120), 102)
        settled { model.store.transcript(key).items.last().text.length > 800 }
        compose.onNodeWithTag("jump-to-latest").assertIsDisplayed()
        work.performScrollTo().performClick()
        work.performScrollTo().performTouchInput { longClick() }
        compose.onNodeWithTag("work-details").assertIsDisplayed()
    }
}
