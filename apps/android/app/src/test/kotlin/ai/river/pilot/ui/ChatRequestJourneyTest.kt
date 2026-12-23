package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.Delivery
import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemRequest
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Question
import ai.river.pilot.kit.SnoozePreset
import android.app.Application
import android.net.ConnectivityManager
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotFocused
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeRight
import androidx.compose.ui.text.AnnotatedString
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ChatRequestJourneyTest : RiverPilotJourneyBase() {
    private val field
        get() = compose.onNodeWithTag("composer")

    private val send
        get() = compose.onNodeWithTag("send")

    private val toggle
        get() = compose.onNodeWithTag("request-toggle-q1")

    private val answerButton
        get() = compose.onNodeWithTag("answer")

    @Test
    fun minimizeKeepsTheAnswerSeparateFromTheMessageAndRestoresItOffline() {
        connect()
        val key = open(host.waitingThread)
        compose.onNodeWithTag("answer-text-q1").assertDoesNotExist()
        field.performTextInput("Use roots")
        field.assertTextContains("Use roots")
        compose.onNodeWithTag("docked-question").assertIsDisplayed()
        accessibleTarget(toggle)
        toggle.performClick()
        compose.onNodeWithTag("docked-question").assertDoesNotExist()
        val bounds = toggle.getBoundsInRoot()
        assertTrue((bounds.bottom - bounds.top).value in 48f..49f)
        field.performTextInput("Check both clients")
        field.assertTextContains("Check both clients")
        assertTrue(model.drafts.hasDraft(key))
        toggle.performClick()
        field.assertIsNotFocused().assertTextContains("Use roots")
        assertEquals("Check both clients", model.messageDraft(key).text)
        host.publishOffline()
        settled { model.store.host(key.host)?.online != true }
        answerButton.assertIsNotEnabled()
        send.assertIsNotEnabled()
        field.performTextReplacement("Use roots offline")
        toggle.performClick()
        field.assertTextContains("Check both clients")
        toggle.performClick()
        host.holdSnapshots = true
        host.publishMacs(includeSecond = false)
        settled { model.store.host(key.host)?.online == true }
        field.assertTextContains("Use roots offline")
        send.assertIsNotEnabled()
        assertTrue(host.answers.isEmpty() && host.sends.isEmpty())
        host.releaseSnapshots()
        settled { model.store.host(key.host)?.hasCurrentSnapshot == true }
        send.assertIsEnabled().performClick()
        settled { host.answers.size == 1 }
        field.assertIsNotEnabled()
        send.assertIsNotEnabled()
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun onlyExplicitCollapseSwitchesToSendingMessages() {
        connect()
        open(host.waitingThread)
        field.performTextInput("Answer draft")
        compose.onNodeWithTag("docked-question").assertIsDisplayed()
        toggle.performClick()
        field.assertIsNotFocused().performTextInput("What else is running right now?")
        compose.onNodeWithTag("docked-question").assertDoesNotExist()
        send.assertIsEnabled().performClick()
        settled { host.sends.size == 1 }
        assertTrue(host.answers.isEmpty())
        toggle.assertIsDisplayed().performClick()
        compose.onNodeWithTag("docked-question").assertIsDisplayed()
        field.assertTextContains("Answer draft")
    }

    @Test
    fun arrivingQuestionCannotConsumeQueuedEditsOrTheMessageAndItsFiles() {
        connect()
        val key = open(host.runningThread)
        val queued =
            model.store.host(key.host)!!.snapshot!!.queued.single { it.threadId == key.thread }
        val file = Attachment("draft.txt", "draft.txt", "text/plain")
        compose.runOnIdle { model.messageDraft(key).replace("Message draft", listOf(file)) }
        compose.onNodeWithTag("edit-queued-${queued.id}").performScrollTo().performClick()
        settled { model.messageDraft(key, queued.id).ready }
        compose.onNodeWithTag("queued-editor").performTextReplacement("Queued edit")
        val question = Question("inner", "Which?", listOf("One", "Two"), multiple = true)
        host.publishToolHeader(
            Item(
                id = "outer",
                threadId = key.thread,
                kind = ItemKind.Question,
                seq = 112,
                state = ItemState.Pending,
                text = question.question,
                request = ItemRequest("r", false, listOf(question)),
            )
        )
        waitFor("docked-question")
        compose.onNodeWithTag("attach").assertDoesNotExist()
        compose.onNodeWithTag("remove-attachment").assertDoesNotExist()
        compose.onNodeWithTag("option-One").performClick()
        field.performTextInput("Details")
        compose.onNodeWithTag("option-Two").performClick()
        send.performClick()
        settled { host.answers.size == 1 }
        val args = host.answers.single().getValue("args").jsonObject
        assertEquals("outer", text(args, "id"))
        val answer = args.getValue("answers").jsonObject.getValue("inner").jsonObject
        assertEquals("Details", text(answer, "text"))
        assertEquals(
            listOf("One", "Two"),
            answer.getValue("selected").jsonArray.map { it.jsonPrimitive.content },
        )
        compose.onNodeWithTag("request-toggle-outer").performClick()
        field.assertTextContains("Message draft")
        assertEquals(listOf(file), model.messageDraft(key).attachments)
        assertEquals("Queued edit", model.messageDraft(key, queued.id).text)
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun aBatchKeepsItsStepEditorsSeparateFromTheMessageComposer() {
        connect()
        val key = open(host.runningThread)
        field.performTextInput("Message draft")
        val questions = listOf(Question("first", "First?"), Question("second", "Second?"))
        host.publishToolHeader(
            Item(
                id = "batch",
                threadId = key.thread,
                kind = ItemKind.Question,
                seq = 112,
                state = ItemState.Pending,
                text = "Questions",
                request = ItemRequest("r", false, questions),
            )
        )
        waitFor("answer-text-first")
        compose.onNodeWithTag("answer-text-first").performTextInput("First reply")
        compose.onNodeWithTag("next").performClick()
        compose.onNodeWithTag("answer-text-second").performTextInput("Second reply")
        answerButton.performClick()
        settled { host.answers.size == 1 }
        val answers =
            host.answers.single().getValue("args").jsonObject.getValue("answers").jsonObject
        assertEquals("First reply", text(answers.getValue("first").jsonObject, "text"))
        assertEquals("Second reply", text(answers.getValue("second").jsonObject, "text"))
        field.assertTextContains("Message draft")
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun restoringAFailedMessageRevealsItWithoutReplacingTheAnswer() {
        connect()
        val key = open(host.waitingThread)
        field.performTextInput("My answer")
        host.publishOffline()
        settled { model.store.host(key.host)?.online == false }
        val file = Attachment("draft.txt", "draft.txt", "text/plain")
        compose.runOnIdle {
            model.store.send(
                key.host,
                key.thread,
                "Failed message",
                delivery = Delivery.QueueAfterTurn,
                attachments = listOf(file),
            )
        }
        settled { model.store.pending.value[key]?.singleOrNull()?.error != null }
        compose.onNodeWithText("Restore").performScrollTo().performClick()
        compose.onNodeWithTag("docked-question").assertDoesNotExist()
        field.assertTextContains("Failed message")
        compose.onNodeWithTag("remove-attachment").assertIsDisplayed()
        assertTrue(model.store.pending.value[key].isNullOrEmpty())
        toggle.performClick()
        field.assertTextContains("My answer")
        assertEquals(listOf(file), model.messageDraft(key).attachments)
        assertTrue(host.sends.isEmpty() && host.answers.isEmpty())
    }

    @Test
    fun snoozingRejectsSameFrameEditsAndSubmission() {
        connect()
        val key = open(host.waitingThread)
        field.performTextInput("Saved answer")
        val edit = field.fetchSemanticsNode().config[SemanticsActions.SetText].action!!
        val submit = send.fetchSemanticsNode().config[SemanticsActions.OnClick].action!!
        val answer = answerButton.fetchSemanticsNode().config[SemanticsActions.OnClick].action!!
        compose.runOnIdle {
            model.snoozes.snooze(key.host, key.thread, "q1", SnoozePreset.OneHour)
            edit(AnnotatedString("Late edit"))
            submit()
            answer()
            val draft = model.drafts.drafts.value.values.single()
            assertEquals("Saved answer", draft.answers.values.single().text)
            assertTrue(!draft.sending)
        }
        waitFor("snoozed-requests-bar")
        assertTrue(host.sends.isEmpty() && host.answers.isEmpty())
    }

    @Test
    fun aReplacedInnerQuestionRejectsInputBeforeRecomposition() {
        connect()
        val key = open(host.waitingThread)
        val explain =
            compose
                .onNodeWithTag("explain")
                .fetchSemanticsNode()
                .config[SemanticsActions.OnClick]
                .action!!
        field.performTextInput("First answer")
        val edit = field.fetchSemanticsNode().config[SemanticsActions.SetText].action!!
        val submit = send.fetchSemanticsNode().config[SemanticsActions.OnClick].action!!
        val original = model.store.transcript(key).items.single { it.id == "q1" }
        val replacement = Question("new", "New question?")
        compose.mainClock.autoAdvance = false
        try {
            host.publishToolHeader(
                original.copy(request = ItemRequest("r", false, listOf(replacement)))
            )
            settled {
                model.store.transcript(key).items.any { it.singleQuestion?.id == replacement.id }
            }
            compose.runOnUiThread {
                edit(AnnotatedString("Late edit"))
                submit()
                explain()
                val draft = model.drafts.drafts.value.values.single()
                assertTrue(draft.explanations.isEmpty())
                assertEquals("First answer", draft.answers.values.single().text)
                assertTrue(!draft.sending)
            }
        } finally {
            compose.mainClock.autoAdvance = true
        }
        field.assertTextContains("")
        assertTrue(host.sends.isEmpty() && host.answers.isEmpty())
        field.performTextInput("Replacement answer")
        send.performClick()
        settled { host.answers.size == 1 }
        val sent = host.answers.single().getValue("args").jsonObject.getValue("answers").jsonObject
        assertEquals(setOf(replacement.id), sent.keys)
        assertEquals("Replacement answer", text(sent.getValue(replacement.id).jsonObject, "text"))
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun staleEditorAndSendActionsCannotFollowTheComposerAcrossDestinations() {
        connect()
        val key = open(host.waitingThread)
        field.performTextInput("Answer")
        val edit = field.fetchSemanticsNode().config[SemanticsActions.SetText].action!!
        val submit = send.fetchSemanticsNode().config[SemanticsActions.OnClick].action!!
        val collapse = toggle.fetchSemanticsNode().config[SemanticsActions.OnClick].action!!
        compose.runOnIdle {
            collapse()
            submit()
        }
        field.performTextInput("Message")
        val messageSend = send.fetchSemanticsNode().config[SemanticsActions.OnClick].action!!
        val expand = toggle.fetchSemanticsNode().config[SemanticsActions.OnClick].action!!
        compose.runOnIdle {
            expand()
            messageSend()
        }
        compose.runOnIdle { edit(AnnotatedString("Late edit")) }
        field.assertTextEquals("Answer")
        assertEquals("Message", model.messageDraft(key).text)
        assertTrue(model.store.pending.value[key].isNullOrEmpty())
        assertTrue(model.drafts.drafts.value.values.none { it.sending })
        assertTrue(host.answers.isEmpty() && host.sends.isEmpty())
    }

    // q1 is already visible before the relay delivers the other requests.
    private fun waitForRequestCount(count: Int) {
        val position =
            RuntimeEnvironment.getApplication().getString(R.string.request_count, 1, count)
        val first = hasTestTag("request-toggle-q1") and hasText(position)
        settled("q1 showing $position") {
            compose.onAllNodes(first).fetchSemanticsNodes().size == 1
        }
    }

    @Test
    fun steppingBetweenRequestsKeepsPendingApprovalLockedAndAnswerIntact() {
        connect()
        val key = open(host.waitingThread)
        field.performTextInput("Use the roots")
        host.publishApproval(key.thread)
        waitForRequestCount(2)
        val next = compose.onNodeWithContentDescription("Next request")
        val previous = compose.onNodeWithContentDescription("Previous request")
        next.performClick()
        compose.onNodeWithTag("approve").performClick()
        settled { host.approvals.isNotEmpty() }
        field.performTextInput("Keep this draft")
        compose.onNodeWithTag("request-toggle-another").performClick()
        previous.performClick()
        field.assertTextContains("Use the roots")
        next.performClick()
        field.assertTextContains("Keep this draft")
        compose.onNodeWithTag("approve").assertIsNotEnabled()
        previous.performClick()
        answerButton.performClick()
        settled { host.answers.isNotEmpty() }
        assertEquals(1, host.approvals.size)
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun rollingThroughMultipleQuestionsWrapsAndSupportsHorizontalSwipe() {
        connect()
        val key = open(host.waitingThread)
        val q2 =
            Item(
                id = "q2",
                threadId = key.thread,
                kind = ItemKind.Question,
                seq = 111,
                at = "2031-05-03T01:00:00Z",
                state = ItemState.Pending,
                text = "Second decision?",
                request = ItemRequest("r2", false, listOf(Question("q2-inner", "Second decision?"))),
            )
        host.publishToolHeader(q2)
        host.publishToolHeader(
            Item(
                id = "q3",
                threadId = key.thread,
                kind = ItemKind.Question,
                seq = 112,
                at = "2031-05-03T02:00:00Z",
                state = ItemState.Pending,
                text = "Third decision?",
                request = ItemRequest("r3", false, listOf(Question("q3-inner", "Third decision?"))),
            )
        )
        waitForRequestCount(3)
        val next = compose.onNodeWithContentDescription("Next request")
        val previous = compose.onNodeWithContentDescription("Previous request")
        // Previous wraps from first to last without being blocked.
        previous.assertIsEnabled().performClick()
        compose.onNodeWithTag("request-toggle-q3").assertIsDisplayed()
        // Next wraps from last back to first.
        next.assertIsEnabled().performClick()
        compose.onNodeWithTag("request-toggle-q1").assertIsDisplayed()
        // Horizontal swipe rolls forward and back without transferring text or focus.
        field.performTextInput("First")
        compose.onNodeWithTag("docked-question").performTouchInput { swipeLeft() }
        compose.onNodeWithTag("request-toggle-q2").assertIsDisplayed()
        compose.onNodeWithContentDescription("Your answer").assertIsNotFocused()
        field.performTextInput("Second")
        compose.onNodeWithTag("docked-question").performTouchInput { swipeRight() }
        compose.onNodeWithTag("request-toggle-q1").assertIsDisplayed()
        field.assertIsNotFocused().assertTextEquals("First")
        // Replacing a non-selected request without changing the count keeps swipe callbacks fresh.
        host.publishToolHeader(q2.copy(state = ItemState.Resolved))
        host.publishToolHeader(
            Item(
                id = "q4",
                threadId = key.thread,
                kind = ItemKind.Question,
                seq = 113,
                at = "2031-05-03T03:00:00Z",
                state = ItemState.Pending,
                text = "Fourth decision?",
                request = ItemRequest("r4", false, listOf(Question("q4-inner", "Fourth decision?"))),
            )
        )
        settled {
            val items = model.store.transcript(key).items
            items.any { it.id == "q4" && it.isPendingRequest } &&
                items.none { it.id == "q2" && it.isPendingRequest }
        }
        compose.onNodeWithTag("docked-question").performTouchInput { swipeLeft() }
        compose.onNodeWithTag("request-toggle-q3").assertIsDisplayed()
        compose.onNodeWithTag("docked-question").performTouchInput { swipeLeft() }
        compose.onNodeWithTag("request-toggle-q4").assertIsDisplayed()
    }

    @Test
    fun singleQuestionActionsShareARowAndTheAnswerFieldSitsAboveSend() {
        connect()
        open(host.waitingThread)
        val skip = compose.onNodeWithTag("skip").getBoundsInRoot()
        val explain = compose.onNodeWithTag("explain").getBoundsInRoot()
        val answer = answerButton.getBoundsInRoot()
        assertTrue(skip.right <= explain.left && explain.right < answer.left)
        assertEquals((skip.top + skip.bottom).value / 2, (answer.top + answer.bottom).value / 2, 1f)
        assertTrue(field.getBoundsInRoot().bottom <= send.getBoundsInRoot().top)
        compose.onNodeWithTag("dismiss").assertDoesNotExist()
        compose.onNodeWithTag("question-more").assertDoesNotExist()
        compose.onNodeWithTag("snooze").assertDoesNotExist()
        assertTrue(host.answers.isEmpty() && host.sends.isEmpty())
    }

    @Test
    fun snoozingQuestionsHidesThemIntoBarAndUnsnoozeRestoresThem() {
        connect()
        val key = open(host.waitingThread)
        host.publishToolHeader(
            Item(
                id = "q2",
                threadId = key.thread,
                kind = ItemKind.Question,
                seq = 111,
                at = "2031-05-03T01:00:00Z",
                state = ItemState.Pending,
                text = "Second decision?",
                request = ItemRequest("r2", false, listOf(Question("q2-inner", "Second decision?"))),
            )
        )
        waitForRequestCount(2)
        // A question snoozed from Needs you also leaves the chat dock.
        compose.runOnIdle { model.snoozes.snooze(key.host, key.thread, "q1", SnoozePreset.OneHour) }
        // Rolls forward to q2 and surfaces the snoozed bar.
        compose.onNodeWithTag("request-toggle-q2").assertIsDisplayed()
        compose.onNodeWithTag("snoozed-requests-bar").assertIsDisplayed()
        // Snoozing the last active question clears the dock while keeping the composer ready.
        compose.runOnIdle {
            model.snoozes.snooze(key.host, key.thread, "q2", SnoozePreset.ThreeHours)
        }
        compose.onNodeWithTag("docked-question").assertDoesNotExist()
        compose.onNodeWithTag("snoozed-requests-bar").assertIsDisplayed().performClick()
        compose.onNodeWithTag("snoozed-requests-sheet").assertIsDisplayed()
        compose.onNodeWithTag("unsnooze-q1").performClick()
        compose.onNodeWithTag("request-toggle-q1").assertIsDisplayed()
        assertTrue(host.answers.isEmpty())
    }

    @Test
    fun dockedApprovalAllowsOnlyAfterTheMatchingFullBodyArrives() {
        val network =
            RuntimeEnvironment.getApplication().getSystemService(ConnectivityManager::class.java)
        shadowOf(network)
            .setRestrictBackgroundStatus(ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED)
        connect()
        val full = host.approvalText
        host.turns = true
        host.cutRequest("ap1", full.take(12), full.toByteArray().size.toLong())
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.turns == true }
        val key = open(host.approvalThread)
        settled { host.bodyReads.isNotEmpty() }
        val allow = compose.onNodeWithTag("approve")
        allow.assertIsNotEnabled()
        host.finishBody(full, next = null, bytes = full.toByteArray().size)
        settled { model.store.transcript(key).items.any { it.id == "ap1" && it.text == full } }
        compose.onNodeWithText(full).assertIsDisplayed()
        allow.assertIsEnabled()
        assertTrue(host.approvals.isEmpty())
    }

    @Test
    fun failedAnswerSurvivesMinimizeAndRetriesOnlyToItsRequest() {
        connect()
        val key = open(host.waitingThread)
        host.rejectAnswer = true
        field.performTextInput("Keep both pins")
        send.performClick()
        settled { model.drafts.drafts.value.values.singleOrNull()?.error != null }
        toggle.performClick()
        field.performTextInput("Review before rollout")
        toggle.performClick()
        field.assertTextContains("Keep both pins")
        host.rejectAnswer = false
        send.performClick()
        settled { host.answers.size == 2 }
        assertEquals(host.answers.first()["args"], host.answers.last()["args"])
        send.assertIsNotEnabled()
        answerButton.assertIsNotEnabled()
        toggle.performClick()
        field.assertTextContains("Review before rollout")
        assertTrue(model.drafts.hasDraft(key))
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun longPressQueuesButATapStillSteers() {
        connect()
        open(host.runningThread)
        field.performTextInput("After the review")
        send.performTouchInput { longClick() }
        assertTrue(host.sends.isEmpty())
        compose.onNodeWithTag("send-after-turn").performClick()
        settled { host.sends.size == 1 }
        field.performTextInput("Join now")
        send.performClick()
        settled { host.sends.size == 2 }
        assertEquals(
            listOf("queue_after_turn", "steer"),
            host.sends.map {
                text(it.getValue("args").jsonObject.getValue("action").jsonObject, "delivery")
            },
        )
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun growingTheSameReplyFollowsOnlyWhileReadingTheBottom() {
        connect()
        val key = open(host.runningThread)
        for (seq in 20..56) host.publishItem(
            key.thread,
            "earlier-$seq",
            "assistant",
            "Entry $seq",
            seq,
        )
        fun stream(lines: Int) {
            val content = (1..lines).joinToString("\n\n") { "Paragraph $it" }
            host.publishToolHeader(
                Item(
                    id = "tail",
                    display = "reply",
                    threadId = key.thread,
                    kind = ItemKind.Assistant,
                    seq = 57,
                    state = ItemState.Running,
                    text = content,
                )
            )
            settled { model.store.transcript(key).items.lastOrNull()?.text == content }
            compose.waitForIdle()
        }
        stream(3)
        stream(45)
        val jump = compose.onNodeWithTag("jump-to-latest")
        jump.assertDoesNotExist()
        val list = compose.onNode(hasScrollToIndexAction())
        val last = compose.onNodeWithTag("assistant-tail")
        val bottom = last.getBoundsInRoot().bottom
        list.performTouchInput { swipeDown() }
        jump.assertIsDisplayed()
        val anchor = model.store.transcript(key).scrollAnchor
        stream(80)
        assertEquals(anchor, model.store.transcript(key).scrollAnchor)
        jump.performClick()
        stream(95)
        jump.assertDoesNotExist()
        assertEquals(bottom.value, last.getBoundsInRoot().bottom.value, 1f)
    }
}
