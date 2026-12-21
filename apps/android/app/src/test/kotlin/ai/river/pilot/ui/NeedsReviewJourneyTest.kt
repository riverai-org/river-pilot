package ai.river.pilot.ui

import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.toJson
import android.app.Application
import android.net.ConnectivityManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertContentDescriptionEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import java.time.Instant
import kotlinx.serialization.json.buildJsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class NeedsReviewJourneyTest : RiverPilotJourneyBase() {
    @Test
    fun allRequestsAndBackFromSourceRestoreTheFilteredScrollPosition() {
        connect()
        val since = Instant.now().minusSeconds(430).toString()
        val actions =
            (10..29).map { id ->
                Need(
                    id = "$id",
                    kind = "decision",
                    declaredKind = "action",
                    title = "Review $id",
                    threadId = host.waitingThread,
                    since = since,
                )
            }
        host.publishNeeds(actions)
        settled { model.store.needs.value[host.id]?.needs == actions }
        openInbox()
        val filter = compose.onNodeWithTag("needs-filter-actions")
        filter.performScrollTo().performClick()
        compose.onNodeWithTag("needs-list").performScrollToIndex(9).performSemanticsAction(
            SemanticsActions.ScrollBy
        ) {
            it(0f, 20f)
        }
        val row = compose.onNodeWithTag("need-20")
        val position = row.assertIsDisplayed().getUnclippedBoundsInRoot()
        row.performClick()
        compose.onNodeWithTag("inbox-age-20").assertTextEquals("7m")
        compose.onNodeWithTag("needs-all").performClick()
        filter.assertIsSelected()
        assertEquals(position, row.getUnclippedBoundsInRoot())
        val jump = compose.onNodeWithTag("needs-jump-${host.id}/${host.waitingThread}/need:20")
        accessibleTarget(jump)
        jump
            .assertContentDescriptionEquals(
                "Open ${host.waitingTitle} on ${model.store.host(host.id)!!.name}"
            )
            .performClick()
        waitFor("composer")
        assertEquals(ThreadKey(host.id, host.waitingThread), model.route)
        compose.onNodeWithTag("back").performClick()
        waitFor("needs-list")
        filter.assertIsSelected()
        assertEquals(position, row.getUnclippedBoundsInRoot())
    }

    @Test
    fun focusedRequestKeepsNavigationSeparateFromPeekAndOpen() {
        connect()
        openInbox()
        compose.onNodeWithTag("inbox-q1").performClick()
        val back = compose.onNodeWithTag("needs-all")
        val close = compose.onNodeWithTag("needs-close")
        val position = compose.onNodeWithTag("needs-position").assertIsDisplayed()
        accessibleTarget(back)
        accessibleTarget(close)
        assertTrue(back.getUnclippedBoundsInRoot().right < close.getUnclippedBoundsInRoot().left)
        val peek = compose.onNodeWithTag("needs-peek").performScrollTo()
        val open = compose.onNodeWithTag("needs-open-thread").performScrollTo()
        accessibleTarget(peek)
        accessibleTarget(open)
        assertTrue(
            open.getUnclippedBoundsInRoot().bottom <= position.getUnclippedBoundsInRoot().top
        )
        peek.performClick()
        waitFor("thread-peek")
        compose.onNodeWithTag("peek-close").performClick()
        waitFor("thread-peek", present = false)
        assertNull(model.route)
        open.performClick()
        settled { model.route == ThreadKey(host.id, host.waitingThread) }
        assertTrue(host.answers.isEmpty() && host.approvals.isEmpty())
    }

    @Test
    fun questionUsesTheSameChoiceAndAnswerStateAsChat() {
        connect()
        openInbox()
        compose.onNodeWithTag("inbox-q1").performClick()
        val option = compose.onNodeWithTag("option-Roots")
        val answer = compose.onNodeWithTag("answer")
        assertEquals(Role.RadioButton, option.fetchSemanticsNode().config[SemanticsProperties.Role])
        accessibleTarget(option)
        answer.assertIsNotEnabled()
        option.performClick().assertIsSelected()
        answer.assertIsEnabled()
        compose.onNodeWithTag("needs-jump-${host.id}/${host.waitingThread}/q1").performClick()
        waitFor("composer")
        option.assertIsSelected().performClick()
        answer.assertIsNotEnabled()
        compose.onNodeWithTag("back").performClick()
        waitFor("needs-focus")
        answer.assertIsNotEnabled()
        assertTrue(host.answers.isEmpty())
    }

    @Test
    fun movesBetweenPendingRequestsAndRetainsDraftUntilHostResolution() {
        connect()
        openInbox()
        val approval = compose.onNodeWithTag("inbox-ap1")
        accessibleTarget(approval)
        approval.performClick()
        compose.onNodeWithTag("needs-previous").assertIsNotEnabled()
        val next = compose.onNodeWithTag("needs-next")
        accessibleTarget(next)
        next.performClick()
        next.assertIsNotEnabled()
        val question = model.store.host(host.id)!!.snapshot!!.items.single { it.id == "q1" }
        val input =
            compose.onNodeWithTag("answer-text-${question.request!!.questions!!.single().id}")
        input.performScrollTo().performTextInput("Draft")
        compose.onNodeWithTag("needs-previous").performClick()
        compose.onNodeWithTag("approve").performClick()
        settled { host.approvals.isNotEmpty() }
        compose.onNodeWithTag("approve").assertIsNotEnabled()
        input.assertDoesNotExist()
        host.resolveRequest("ap1")
        host.finishApproval()
        waitFor("answer")
        input.assertTextContains("Draft")
        compose.onNodeWithTag("needs-previous").assertIsNotEnabled()
        next.assertIsNotEnabled()
        assertTrue(host.answers.isEmpty())
        host.resolveRequest("q1")
        waitFor("inbox-empty")
        compose.onNodeWithTag("needs-focus").assertDoesNotExist()
    }

    @Test
    fun filtersBeforeSteppingAndDoesNotAdvanceOutsideTheChosenCategory() {
        connect()
        val pr =
            Need(id = "pr", kind = "pr_pending", title = "Review", threadId = host.waitingThread)
        val decision =
            Need(
                id = "d",
                kind = "decision",
                title = "Decision",
                questionId = "q1",
                threadId = host.waitingThread,
            )
        host.publishNeeds(listOf(pr, decision))
        settled { model.store.needs.value[host.id]?.needs?.size == 2 }
        openInbox()
        compose.onNodeWithTag("needs-filter-all").assertIsSelected().assertTextContains("All 3")
        val chip = compose.onNodeWithTag("needs-filter-questions")
        accessibleTarget(chip)
        chip.assertTextContains("Questions 1").performClick()
        compose.onNodeWithTag("inbox-ap1").assertDoesNotExist()
        compose.onNodeWithTag("inbox-q1").performClick()
        compose.onNodeWithTag("needs-next").assertIsNotEnabled()
        host.publishNeeds(listOf(pr))
        settled { model.store.needs.value[host.id]?.needs?.size == 1 }
        host.resolveRequest("q1")
        waitFor("needs-filter-questions")
        chip.assertIsSelected()
        compose.onNodeWithTag("needs-filter-empty").assertIsDisplayed()
        compose.onNodeWithTag("inbox-empty").assertDoesNotExist()
        compose.onNodeWithTag("needs-filter-pullRequests").performScrollTo().performClick()
        compose.onNodeWithTag("need-pr").assertIsDisplayed()
    }

    @Test
    fun peekReadsOnlyTheRequestedThreadAndDoesNotAcknowledgeOrAnswerIt() {
        connect()
        val key = ThreadKey(host.id, host.waitingThread)
        openInbox()
        compose.onNodeWithTag("needs-filter-questions").performClick()
        val peek = compose.onNodeWithTag("needs-peek")
        accessibleTarget(peek)
        val actions = host.actions.size
        peek.performClick()
        waitFor("thread-peek")
        settled { model.store.transcript(key).loaded }
        host.publishItem(key.thread, "tail", "assistant", "New context", 250)
        settled { model.store.transcript(key).items.any { it.id == "tail" } }
        compose.onNodeWithText("New context").assertIsDisplayed()
        val inSheet = hasAnyAncestor(hasTestTag("thread-peek"))
        for (tag in listOf("approve", "answer", "dismiss", "composer")) compose
            .onNode(hasTestTag(tag) and inSheet)
            .assertDoesNotExist()
        compose.onNodeWithTag("peek-close").performClick()
        waitFor("thread-peek", present = false)
        assertNull(model.route)
        assertEquals(actions, host.actions.size)
        assertTrue(host.approvals.isEmpty() && host.answers.isEmpty() && host.sends.isEmpty())
        peek.performClick()
        waitFor("peek-open-thread")
        compose.onNodeWithTag("peek-open-thread").performClick()
        settled { model.route == key }
    }

    @Test
    fun peekDoesNotResurrectAQuestionResolvedInTheTranscript() {
        connect()
        val key = ThreadKey(host.id, host.waitingThread)
        fun question() = model.store.host(host.id)!!.snapshot!!.items.single { it.id == "q1" }
        val resolved = question().copy(state = ItemState.Resolved)
        host.transcriptPages = { args ->
            buildJsonObject {
                put("threadId", args.getValue("threadId"))
                put("items", listOf(resolved).toJson())
            }
        }
        openInbox()
        compose.onNodeWithTag("needs-filter-questions").performClick()
        compose.onNodeWithTag("needs-peek").performClick()
        waitFor("thread-peek")
        // The store may have prefetched a pending page before the fixture answered it.
        compose.runOnIdle { model.store.resync(key.host) }
        settled {
            model.store.transcript(key).items.any {
                it.id == resolved.id && it.state == ItemState.Resolved
            }
        }
        assertTrue(question().isPendingRequest)
        compose.onNodeWithTag("peek-pending-question").assertDoesNotExist()
        compose.onNodeWithTag("thread-peek").assertIsDisplayed()
    }

    @Test
    fun peekSeparatesTheCurrentQuestionEvenBeyondTheTailAndKeepsEarlierContextScrollable() {
        connect()
        val key = ThreadKey(host.id, host.waitingThread)
        val question =
            model.store
                .host(host.id)!!
                .snapshot!!
                .items
                .single { it.id == "q1" }
                .request!!
                .questions!!
                .single()
                .question
        openInbox()
        compose.onNodeWithTag("needs-filter-questions").performClick()
        compose.onNodeWithTag("needs-peek").performClick()
        waitFor("peek-pending-question")
        settled { model.store.transcript(key).loaded }
        val sheet = compose.onNodeWithTag("thread-peek")
        val shortHeight = sheet.fetchSemanticsNode().boundsInRoot.height
        val inSheet = hasAnyAncestor(hasTestTag("thread-peek"))
        val pending = compose.onNode(hasText(question) and inSheet)
        pending.assertIsDisplayed()
        repeat(26) {
            host.publishItem(key.thread, "reply-$it", "assistant", "Context $it", 250 + it)
        }
        settled { model.store.transcript(key).items.any { it.id == "reply-25" } }
        assertTrue(sheet.fetchSemanticsNode().boundsInRoot.height > shortHeight)
        pending.assertIsDisplayed()
        compose.onNodeWithText("Context 25").assertIsDisplayed()
        compose.onNodeWithTag("peek-transcript").performScrollToNode(hasText("Context 2"))
        compose.onNodeWithText("Context 2").assertIsDisplayed()
        compose.onNodeWithTag("peek-open-thread").assertIsDisplayed()
        compose.onNodeWithTag("peek-transcript").performScrollToIndex(0)
        host.resolveRequest("q1")
        waitFor("peek-pending-question", present = false)
        sheet.assertIsDisplayed()
        assertTrue(host.readChanges.isEmpty() && host.answers.isEmpty())
        assertNull(model.route)
    }

    @Test
    fun retryAfterFailedApprovalPageWaitsForTheFullMatchingRequest() {
        // Data Saver prevents a background prefetch from winning the race to the first page.
        val network =
            RuntimeEnvironment.getApplication().getSystemService(ConnectivityManager::class.java)
        shadowOf(network)
            .setRestrictBackgroundStatus(ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED)
        connect()
        val key = ThreadKey(host.id, host.approvalThread)
        val full = host.approvalText
        host.turns = true
        host.cutRequest("ap1", full.take(12), full.toByteArray().size.toLong())
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.turns == true }
        host.holdTranscriptPages = true
        openInbox()
        compose.onNodeWithTag("inbox-ap1").performClick()
        settled { host.heldTranscriptPages.isNotEmpty() }
        host.failTranscriptPage()
        settled { model.store.transcript(key).error != null }
        val allow = compose.onNodeWithTag("approve")
        allow.assertIsNotEnabled()
        compose.onNodeWithTag("approval-load-ap1").performClick()
        settled { host.heldTranscriptPages.isNotEmpty() }
        allow.assertIsNotEnabled()
        host.releaseTranscriptPage()
        settled { model.store.transcript(key).loaded && host.bodyReads.isNotEmpty() }
        allow.assertIsNotEnabled()
        host.finishBody(full, next = null, bytes = full.toByteArray().size)
        waitFor("approval-wait-ap1", present = false)
        compose.onNodeWithText(full).assertIsDisplayed()
        allow.assertIsEnabled()
        assertTrue(host.approvals.isEmpty())
    }

    @Test
    fun returningAfterResolvingTheMiddleRequestRestoresTheListNotAnUnrelatedApproval() {
        connect()
        host.publishNeeds(
            listOf(
                Need(
                    id = "pr",
                    kind = "pr_pending",
                    title = "Review",
                    threadId = host.waitingThread,
                )
            )
        )
        settled { model.store.needs.value[host.id]?.needs?.size == 1 }
        openInbox()
        compose.onNodeWithTag("inbox-q1").performClick()
        compose.onNodeWithTag("needs-next").assertIsEnabled()
        compose.onNodeWithTag("needs-previous").assertIsEnabled()
        compose.onNodeWithTag("needs-jump-${host.id}/${host.waitingThread}/q1").performClick()
        waitFor("composer")
        host.resolveRequest("q1")
        settled {
            model.store.host(host.id)!!.snapshot!!.items.none {
                it.id == "q1" && it.isPendingRequest
            }
        }
        compose.onNodeWithTag("back").performClick()
        waitFor("inbox-ap1")
        compose.onNodeWithTag("needs-focus").assertDoesNotExist()
        compose.onNodeWithTag("inbox-ap1").performClick()
        compose.onNodeWithContentDescription("Back").performClick()
        compose.onNodeWithTag("inbox-ap1").assertIsDisplayed()
    }

    @Test
    fun restoreDesktopDismissalsInTheirOwnFiltersWithoutAnswering() {
        connect()
        val hidden =
            listOf(
                Need(
                    "q",
                    "question",
                    title = "Choose a target",
                    threadId = host.waitingThread,
                    itemId = "q1",
                    dismissed = true,
                    version = "v1",
                ),
                Need(
                    "a",
                    "approval",
                    title = "Review command",
                    threadId = host.approvalThread,
                    itemId = "ap1",
                    dismissed = true,
                    version = "v2",
                ),
            )
        host.publishNeeds(hidden)
        settled { model.store.needs.value[host.id]?.needs == hidden }
        openInbox()
        waitFor("inbox-empty")
        compose.onNodeWithTag("needs-dismissed").assertTextContains("Dismissed (2)")
        compose.onNodeWithTag("needs-filter-approvals").performScrollTo().performClick()
        compose.onNodeWithTag("needs-dismissed").assertTextContains("Dismissed (1)").performClick()
        compose.onNodeWithTag("restore-need-q").assertDoesNotExist()
        compose.onNodeWithTag("restore-need-a").performScrollTo().performClick()
        waitFor("inbox-ap1")
        compose.onNodeWithTag("needs-dismissed").assertDoesNotExist()
        compose.onNodeWithTag("needs-filter-questions").performScrollTo().performClick()
        compose.onNodeWithTag("needs-dismissed").performClick()
        compose.onNodeWithTag("restore-need-q").performScrollTo().performClick()
        waitFor("inbox-q1")
        compose.onNodeWithTag("needs-filter-all").assertTextContains("All 2")
        compose.onNodeWithTag("inbox-q1").performClick()
        compose.onNodeWithTag("dismiss-need-q").performScrollTo().performClick()
        waitFor("needs-dismissed")
        compose.onNodeWithTag("needs-filter-all").assertTextContains("All 1")
        assertTrue(host.answers.isEmpty() && host.approvals.isEmpty())
    }

    @Test
    fun offlineComputerCannotActOnCachedCards() {
        connect()
        openInbox()
        compose.onNodeWithTag("inbox-ap1").performClick()
        compose.onNodeWithTag("approve").assertIsEnabled()
        host.publishOffline()
        settled { model.store.host(host.id)?.online == false }
        compose.onNodeWithTag("needs-offline").assertIsDisplayed()
        compose.onNodeWithTag("approve").assertIsNotEnabled()
        compose.onNodeWithTag("deny").assertIsNotEnabled()
        assertTrue(host.approvals.isEmpty())
    }

    @Test
    fun snoozingInNeedsYouMovesTheQuestionUnderSnoozedAndUnsnoozeRestoresIt() {
        connect()
        openInbox()
        compose.onNodeWithTag("inbox-q1").performClick()
        compose.onNodeWithTag("snooze").performClick()
        compose.onNodeWithTag("snooze-1h").performClick()
        compose.onNodeWithTag("needs-all").performClick()
        compose.onNodeWithTag("inbox-q1").assertDoesNotExist()
        compose.onNodeWithTag("needs-snoozed").assertIsDisplayed().performClick()
        val snoozedId = "${host.id}/${host.waitingThread}/q1"
        compose.onNodeWithTag("needs-unsnooze-$snoozedId").assertIsDisplayed().performClick()
        compose.onNodeWithTag("inbox-q1").assertIsDisplayed()
        assertTrue(host.answers.isEmpty())
    }
}
