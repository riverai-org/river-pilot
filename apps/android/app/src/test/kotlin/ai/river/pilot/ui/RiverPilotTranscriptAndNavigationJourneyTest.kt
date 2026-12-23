package ai.river.pilot.ui

import ai.river.pilot.kit.Need
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadSyncStatus
import android.app.Application
import android.graphics.Bitmap
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTextClearance
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import androidx.compose.ui.test.swipeUp
import java.io.File
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class RiverPilotTranscriptAndNavigationJourneyTest : RiverPilotJourneyBase() {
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

        fun checkQuestionActions() {
            for (tag in listOf("answer", "skip", "explain")) {
                accessibleTarget(compose.onNodeWithTag(tag))
            }
        }

        // Hold a refresh open to check the controls both during and immediately after it.
        host.holdSnapshots = true
        compose.runOnIdle { model.store.resync(host.id) }
        waitFor("sync-status")
        checkQuestionActions()
        accessibleTarget(compose.onNodeWithTag("send"))
        host.releaseSnapshots()
        val key = ThreadKey(host.id, host.waitingThread)
        settled { model.store.currentSyncStatus(key) == ThreadSyncStatus.UpToDate }
        compose.onNodeWithTag("sync-status").assertDoesNotExist()

        checkQuestionActions()
        compose.onNodeWithTag("read-question").assertDoesNotExist()
        val card = compose.onNodeWithTag("docked-question").getBoundsInRoot()
        val cardHeight = card.bottom - card.top
        assertTrue(
            "Two choices without an inline answer field took $cardHeight",
            cardHeight.value in 200f..310f,
        )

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
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun conversationShowsTimesOnRequestAndKeepsTheDraftInSettings() {
        connect()
        val key = open(host.runningThread)
        host.publishStatus(key.thread, ThreadStatus.Idle)
        host.publishItem(
            key.thread,
            "layout-request",
            "user",
            "What changed in the thread view?",
            90,
        )
        host.publishItem(
            key.thread,
            "layout-update",
            "assistant",
            "I checked the conversation screen.",
            91,
        )
        host.publishItem(
            key.thread,
            "layout-reply",
            "assistant",
            "Use the **options menu** for timestamps and settings.",
            92,
            "2025-05-12T08:10:00Z",
            answers = "layout-request",
        )
        settled { model.store.transcript(key).items.any { it.id == "layout-reply" } }
        compose.onNodeWithTag("assistant-layout-reply").assertIsDisplayed()
        val age = compose.onNodeWithTag("age-layout-reply")
        age.assertDoesNotExist()
        val answered = compose.onNodeWithTag("answered-layout-request")
        answered.assertTextEquals("Answered").assertHasClickAction()
        val clock = compose.onNodeWithTag("answer-time-layout-reply")
        clock.assertIsDisplayed()
        compose.onNodeWithTag("answer-quote-layout-reply").assertHasClickAction()
        compose.onNodeWithTag("send").assertIsNotEnabled()
        val preview = File(File("build/reports/conversation").apply { mkdirs() }, "thread.png")
        preview.outputStream().use {
            compose
                .onRoot()
                .captureToImage()
                .asAndroidBitmap()
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        val options = compose.onNodeWithContentDescription("Thread options")
        options.performClick()
        compose.onNodeWithText("Show timestamps").performClick()
        age.assertIsDisplayed()
        clock.assertDoesNotExist()
        answered.assertTextContains("Answered ·", substring = true)
        val composer = compose.onNodeWithTag("composer")
        composer.performTextInput("Follow up")
        options.performClick()
        compose.onNodeWithText("Settings").performClick()
        compose.onNodeWithTag("settings-back").performClick()
        settled { model.messageDraft(key).ready }
        composer.assertTextContains("Follow up")
        age.assertIsDisplayed()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun delayedSendConfirmationKeepsTheOlderReplyBeingRead() {
        connect()
        val key = open(host.runningThread)
        for (seq in 1..45) host.publishItem(
            key.thread,
            "history-$seq",
            "assistant",
            "Transcript entry $seq",
            seq,
            "2025-05-12T08:10:00Z",
        )
        settled { model.store.transcript(key).items.any { it.id == "history-45" } }

        val options = compose.onNodeWithContentDescription("Thread options")
        options.performClick()
        compose.onNodeWithText("Show timestamps").performClick()
        compose.onNodeWithTag("age-history-45").assertIsDisplayed()
        compose.onNodeWithTag("jump-to-latest").assertDoesNotExist()

        val prompt = "Check the latest reply"
        compose.onNodeWithTag("composer").performTextInput(prompt)
        compose.onNodeWithTag("send").performClick()
        settled { host.sends.isNotEmpty() }
        compose.onNode(hasScrollToIndexAction()).performTouchInput { swipeDown() }
        compose.onNodeWithTag("jump-to-latest").assertIsDisplayed()
        val anchor = checkNotNull(model.store.transcript(key).scrollAnchor)
        val row = compose.onNodeWithTag("assistant-${anchor.itemId}")
        options.performClick()
        compose.onNodeWithText("Hide timestamps").performClick()
        compose.onNodeWithTag("jump-to-latest").assertIsDisplayed()
        val top = row.getBoundsInRoot().top

        val action = host.sends.element().getValue("args").jsonObject.getValue("action").jsonObject
        host.publishItem(
            key.thread,
            action.getValue("request").jsonPrimitive.content,
            "user",
            prompt,
            46,
        )
        host.publishItem(key.thread, "fresh-reply", "assistant", "A new reply arrived", 47)
        settled {
            model.store.pending.value[key].isNullOrEmpty() &&
                model.store.transcript(key).items.any { it.id == "fresh-reply" }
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
        for (tag in listOf("skip", "explain")) {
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
        settled { host.answers.size == 1 }
        assertTrue(host.sends.isEmpty())
    }

    @Test
    @Config(qualifiers = "w320dp-h420dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun narrowThreadCanSendAtDoubleTypeWithKeyboardSizedViewport() {
        connect()
        // Exercise the space left to the app by a visible IME. Robolectric does not run an
        // input-method process.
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
        settled { host.answers.size == 1 }
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun triageAnswersOnTheOwningMacFromTheComposer() {
        connect()
        compose.onNodeWithTag("thread-${host.runningThread}").assertIsDisplayed()
        compose.onNodeWithTag("focus-needs-you").assertDoesNotExist()
        compose.onNodeWithTag("thread-${host.waitingThread}").performScrollTo().performClick()
        val option = compose.onNodeWithTag("option-Roots")
        assertEquals(Role.RadioButton, option.fetchSemanticsNode().config[SemanticsProperties.Role])
        option.performClick()
        option.performClick()
        compose.onNodeWithTag("composer").performTextInput("Use the roots")
        compose.onNodeWithContentDescription("Send written answer").performClick()

        settled { host.answers.isNotEmpty() }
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
        settled { host.answers.isNotEmpty() }
        val answer =
            host.answers
                .element()
                .getValue("args")
                .jsonObject
                .getValue("answers")
                .jsonObject
                .getValue("q1")
                .jsonObject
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
        assertEquals(
            "Answered",
            first.fetchSemanticsNode().config[SemanticsProperties.StateDescription],
        )
        compose.onNodeWithTag("next").performClick()
        second.assertIsSelected()
        compose.onNodeWithTag("read-question").performScrollTo().performClick()
        val inSheet = hasAnyAncestor(hasTestTag("expanded-question"))
        compose
            .onNode(hasTestTag("answer-text-q2") and inSheet)
            .performScrollTo()
            .performTextInput("Ship the reviewed changes")
        compose.onNode(hasContentDescription("Question 1 of 2") and inSheet).performClick()
        compose.onNode(hasTestTag("option-Roots") and inSheet).assertIsSelected()
        compose.onNode(hasContentDescription("Question 2 of 2") and inSheet).performClick()
        compose
            .onNode(hasTestTag("answer-text-q2") and inSheet)
            .assertTextContains("Ship the reviewed changes")
        compose.onNode(hasTestTag("answer") and inSheet).assertIsDisplayed().performClick()
        settled { host.answers.isNotEmpty() }
        val answers =
            host.answers.element().getValue("args").jsonObject.getValue("answers").jsonObject
        assertEquals(
            "Roots",
            answers
                .getValue("q1")
                .jsonObject
                .getValue("selected")
                .jsonArray
                .single()
                .jsonPrimitive
                .content,
        )
        assertEquals(
            "Ship the reviewed changes",
            answers.getValue("q2").jsonObject.getValue("text").jsonPrimitive.content,
        )
    }

    @Test
    @Config(qualifiers = "w360dp-h800dp-night")
    fun answerRemainsReachableInDarkModeAtLargeFontScale() {
        connect()
        compose.runOnIdle { fontScale.floatValue = 1.8f }
        accessibleTarget(compose.onNodeWithTag("needs-inbox-open"))
        compose.onNodeWithTag("thread-${host.waitingThread}").performScrollTo().performClick()
        compose
            .onNodeWithTag("composer")
            .assertIsDisplayed()
            .performClick()
            .performTextInput("Readable")
        compose.onNodeWithTag("answer").performScrollTo().assertIsDisplayed().performClick()
        settled { host.answers.isNotEmpty() }
        compose.runOnIdle { assertTrue(surfaceLuminance < 0.5f) }
    }

    @Test
    fun legacyMacKeepsTheDraftWhenAnExistingRecipientIsChosen() {
        connect(newThreads = false)
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        compose.onNodeWithText("Choose a thread").assertIsDisplayed()
        val prompt = "Check the certificate chain"
        compose.onNodeWithTag("new-message-text").performTextInput(prompt)
        compose.onNodeWithTag("new-message-send").assertIsNotEnabled()
        compose.onNodeWithText(host.waitingTitle).performScrollTo().performClick()
        compose.onNodeWithTag("new-message-text").assertTextContains(prompt)
        compose.onNodeWithTag("new-message-send").assertIsDisplayed().performClick()
        settled { host.sends.isNotEmpty() }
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
    fun hiddenRequestPillStillAllowsReviewAndNeverFiltersThreads() {
        connect()
        val pill = compose.onNodeWithTag("needs-inbox-open")
        accessibleTarget(pill)
        pill.assertTextContains("2 need you")
        compose.onNodeWithTag("tab-Search").performClick()
        pill.assertDoesNotExist()
        compose.onNodeWithTag("tab-Threads").performClick()
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("show-request-pill").performClick()
        pill.assertDoesNotExist()
        recreateModel(MobileFixtureHost(true, null))
        waitFor("thread-${host.runningThread}")
        pill.assertDoesNotExist()
        compose.onNodeWithTag("thread-${host.waitingThread}").assertIsDisplayed()
        openInbox()
        waitFor("inbox-q1")
        compose.onNodeWithTag("inbox-ap1").assertIsDisplayed()
        compose.onNodeWithTag("needs-close").performClick()
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("show-request-pill").performClick()
        recreateModel(MobileFixtureHost(true, null))
        waitFor("needs-inbox-open")
        pill.assertTextContains("2 need you")
    }

    @Test
    fun pillTracksLiveRequestsWithoutChangingTheThreadList() {
        connect()
        val pill = compose.onNodeWithTag("needs-inbox-open")
        val tab = compose.onNodeWithTag("tab-Threads")
        val initial = model.store.host(host.id)!!.snapshot!!.threads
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
        assertEquals(initial, model.store.host(host.id)!!.snapshot!!.threads)
        pill.assertTextContains("3 need you")
        assertEquals(
            "3 waiting",
            tab.fetchSemanticsNode().config[SemanticsProperties.StateDescription],
        )
        pill.performClick()
        compose.onNodeWithTag("needs-filter-all").assertTextContains("All 3")
        compose.onNodeWithTag("needs-close").performClick()
        host.publishNeeds(emptyList())
        settled { model.store.needs.value[host.id]?.needs?.isEmpty() == true }
        pill.assertTextContains("2 need you")
        host.resolveRequest("ap1")
        host.resolveRequest("q1")
        waitFor("needs-inbox-open", present = false)
        // The thread still waits even though it no longer exposes a request.
        assertTrue(tab.fetchSemanticsNode().config.contains(SemanticsProperties.StateDescription))
        openInbox()
        waitFor("inbox-empty")
    }

    @Test
    fun archivedTitleAllowsOpeningButNoActionsThatAssumeAFullRow() {
        connect()
        host.retiredTitle = "archived" to "Previous release"
        compose.runOnUiThread { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.thread("archived") != null }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithText("Retired").performScrollTo().performClick()
        val row = compose.onNodeWithTag("thread-archived")
        accessibleTarget(row)
        val semantics = row.fetchSemanticsNode().config
        assertTrue(!semantics.contains(SemanticsActions.CustomActions))
        assertTrue(!semantics.contains(SemanticsActions.OnLongClick))
        compose.onNodeWithTag("show-active").performClick()
        row.assertDoesNotExist()
        compose.onNodeWithTag("thread-${host.runningThread}").assertIsDisplayed()
        assertTrue(host.actions.isEmpty())
    }

    @Test
    fun startingInAWarpQueuesForTheSameDestinationWhenTheComputerDisconnects() {
        connect()
        val warp = requireNotNull(model.store.host(host.id)?.thread(host.runningThread)?.warp)
        compose.onNodeWithTag("new-in-$warp").performClick()
        settled { model.messageDraft(null).ready }
        val field = compose.onNodeWithTag("new-message-text")
        field.performTextInput("Keep the destination")
        host.publishOffline()
        settled { model.store.host(host.id)?.online != true }
        field.assertTextContains("Keep the destination")
        compose.onNodeWithTag("new-message-send").performClick()
        settled { model.store.threadStarts.queued.value.size == 1 }
        val queued = model.store.threadStarts.queued.value.single().start
        assertEquals(host.id, queued.options.host)
        assertEquals(warp, queued.options.warp)
        assertEquals("Keep the destination", queued.prompt)
        assertTrue(host.creations.isEmpty())
    }

    @Test
    fun warpHeaderRestoresCollapseAndStartsOnItsOwnComputerInTheSelectedWarp() {
        connect()
        val warp =
            requireNotNull(
                model.store
                    .host(host.id)
                    ?.snapshot
                    ?.threads
                    ?.first { it.id == host.runningThread }
                    ?.warp
            )
        val header = compose.onNodeWithTag("collapse-$warp")
        accessibleTarget(header)
        header.performClick()
        compose.onNodeWithTag("thread-${host.runningThread}").assertDoesNotExist()
        recreateModel(MobileFixtureHost(true, null))
        waitFor("collapse-$warp")
        compose.onNodeWithTag("thread-${host.runningThread}").assertDoesNotExist()
        header.performClick()
        compose.onNodeWithTag("thread-${host.runningThread}").assertIsDisplayed()
        val start = compose.onNodeWithTag("new-in-$warp")
        accessibleTarget(start)
        start.performClick()
        settled { model.messageDraft(null).ready }
        compose.onNodeWithTag("new-message-text").performTextInput("Trace the latest build")
        compose.onNodeWithTag("new-message-send").performClick()
        settled { host.creations.isNotEmpty() }
        val frame = host.creations.single()
        assertEquals(host.id, frame.getValue("host").jsonPrimitive.content)
        assertEquals(warp, frame.getValue("args").jsonObject.getValue("warp").jsonPrimitive.content)
    }

    @Test
    fun newMessageStartsAThreadOnTheShownMacAndOpensIt() {
        connect()
        compose.onNodeWithTag("new-message").performClick()
        settled { model.messageDraft(null).ready }
        val header = compose.onNodeWithText("New Thread").assertIsDisplayed().getBoundsInRoot()
        val cancel = compose.onNodeWithText("Cancel").getBoundsInRoot()
        val editor = compose.onNodeWithTag("new-message-text").getBoundsInRoot()
        assertTrue(cancel.right <= header.left)
        val list = compose.onNodeWithTag("new-message-list").getBoundsInRoot()
        assertEquals((list.left + list.right).value, (header.left + header.right).value, 2f)
        assertTrue(header.bottom <= editor.top)
        val prompt = "Review build timing"
        compose.onNodeWithTag("new-message-text").performTextInput(prompt)
        compose.onNodeWithTag("new-message-send").assertIsDisplayed().performClick()
        settled { host.creations.isNotEmpty() && model.route?.thread != null }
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
        settled { model.dashboard.snapshots.value[host.id]?.prs?.isNotEmpty() == true }
        compose.onNodeWithText("1 ready to merge").assertIsDisplayed()
        compose.onNodeWithText("1 ready").assertIsDisplayed()
        val row = compose.onNodeWithTag("pr-pr-check")
        row.assertTextContains("Checks passed")
            .assertTextContains("Approved")
            .assertHasClickAction()
        val preview = File(File("build/reports/dashboard").apply { mkdirs() }, "pull-requests.png")
        preview.outputStream().use {
            compose
                .onRoot()
                .captureToImage()
                .asAndroidBitmap()
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        row.performScrollTo().performTouchInput { longClick() }
        compose.onNodeWithText("Copy link").performClick()
        val clipboard =
            RuntimeEnvironment.getApplication()
                .getSystemService(android.content.ClipboardManager::class.java)
        assertEquals(
            model.dashboard.snapshots.value.getValue(host.id).prs.single().url,
            clipboard.primaryClip?.getItemAt(0)?.text?.toString(),
        )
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
        settled {
            host.id in model.dashboard.snapshots.value &&
                model.store.hosts.value.any { it.name == "Mac mini" && it.snapshot != null }
        }
        host.publishMacs(includeSecond = false)
        settled { model.store.hosts.value.any { it.name == "Mac mini" && !it.online } }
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
        settled {
            model.store.hosts.value.size == 2 && model.store.hosts.value.all { it.snapshot != null }
        }
        val macs = model.store.hosts.value
        compose.onNodeWithTag("tab-Search").performClick()
        compose.onNodeWithTag("search-open").performClick()
        compose.onNodeWithTag("search-field").performTextInput(host.waitingTitle)

        for (mac in macs) {
            val result =
                compose.onNode(hasText(host.waitingTitle) and hasText(mac.name, substring = true))
            result.performScrollTo().assertIsDisplayed()
            val detail =
                result
                    .fetchSemanticsNode()
                    .config[SemanticsProperties.Text]
                    .single { it.text != host.waitingTitle }
                    .text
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
        settled { model.dashboard.snapshots.value[host.id]?.history?.isNotEmpty() == true }
        compose.onNodeWithText("TODAY").assertIsDisplayed()
        compose.onNodeWithText("Reviewed the Android layout").assertIsDisplayed()
        val preview = File(File("build/reports/dashboard").apply { mkdirs() }, "search.png")
        preview.outputStream().use {
            compose
                .onRoot()
                .captureToImage()
                .asAndroidBitmap()
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        compose.onNodeWithText("Reviewed the Android layout").performClick()
        compose.onNodeWithTag("composer").assertIsDisplayed()
        compose.onNodeWithTag("back").performClick()
        compose.onNodeWithTag("search-open").performClick()
        val search = compose.onNodeWithTag("search-field").assertIsFocused()
        search.performTextInput("p")
        waitFor("search-results")
        search.assertIsFocused().performTextClearance()
        compose.onNodeWithTag("search-results").assertDoesNotExist()
        search.assertIsFocused().performTextInput("pinning")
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
        assertEquals(
            ai.river.pilot.kit.TranscriptState.WINDOW,
            model.store.transcript(key).shown.size,
        )
        assertTrue(model.store.transcript(key).hidesEarlier)

        // Streaming more messages while following newest keeps the window bounded at WINDOW.
        for (seq in 151..250) {
            host.publishItem(key.thread, "win-$seq", "assistant", "Windowed reply $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "win-250" } }
        assertEquals(
            ai.river.pilot.kit.TranscriptState.WINDOW,
            model.store.transcript(key).shown.size,
        )
        assertEquals("win-250", model.store.transcript(key).shown.last().id)

        // Scroll upward without tapping "Load earlier", open Settings, and receive 100 more
        // messages
        // while Settings is open: returning keeps the same message at the same screen position.
        compose
            .onNode(hasScrollToIndexAction())
            .performScrollToNode(hasTestTag("assistant-win-180"))
        compose.waitForIdle()
        val midRow = compose.onNodeWithTag("assistant-win-180").assertIsDisplayed()
        val midTopBefore = midRow.getBoundsInRoot().top.value
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithText("Settings").performClick()
        for (seq in 251..350) {
            host.publishItem(key.thread, "win-$seq", "assistant", "Windowed reply $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "win-350" } }
        compose.onNodeWithTag("settings-back").performClick()
        compose.waitForIdle()
        val midTopAfter = midRow.assertIsDisplayed().getBoundsInRoot().top.value
        assertEquals(midTopBefore, midTopAfter, 4f)

        // Reveal earlier messages, open Settings, and return: the revealed window stays intact.
        compose.onNode(hasScrollToIndexAction()).performScrollToIndex(0)
        compose.onNodeWithTag("load-earlier").assertIsDisplayed().performClick()
        settled { model.store.transcript(key).shown.any { it.id == "win-51" } }
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithText("Settings").performClick()
        compose.onNodeWithTag("settings-back").performClick()
        settled { model.messageDraft(key).ready }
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
        assertEquals(
            ai.river.pilot.kit.TranscriptState.WINDOW,
            model.store.transcript(key).shown.size,
        )
        assertEquals("win-470", model.store.transcript(key).shown.last().id)
    }

    @Test
    fun shortPaginatedLoadEarlierLeavesFollowModeAndResetsWindowOnReturnToNewest() {
        connect()
        val thread = host.runningThread
        fun pageItems(range: IntRange) =
            JsonArray(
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
                }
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

        // "Load earlier" is immediately visible while following newest; tapping it leaves follow
        // mode.
        compose.onNodeWithTag("load-earlier").assertIsDisplayed().performClick()
        settled { model.store.transcript(key).items.any { it.id == "short-1" } }
        compose.waitForIdle()
        assertTrue(model.store.transcript(key).floor != null)

        // Return to newest by sending a message; streaming 120 more entries stays bounded at
        // WINDOW.
        compose.onNodeWithTag("composer").performTextInput("Resume following newest")
        compose.onNodeWithTag("send").performClick()
        settled { host.sends.isNotEmpty() }
        for (seq in 23..145) {
            host.publishItem(key.thread, "short-$seq", "assistant", "Short page message $seq", seq)
        }
        settled { model.store.transcript(key).items.any { it.id == "short-145" } }
        assertEquals(
            ai.river.pilot.kit.TranscriptState.WINDOW,
            model.store.transcript(key).shown.size,
        )
        assertEquals("short-145", model.store.transcript(key).shown.last().id)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun loadEarlierPreservesReadingRowPositionAndCancelsIfUserScrollsAway() {
        connect()
        val thread = host.runningThread
        fun pageItems(range: IntRange) =
            JsonArray(
                range.map { seq ->
                    buildJsonObject {
                        put("id", "hist-$seq")
                        put("threadId", thread)
                        put("seq", seq)
                        put("kind", "assistant")
                        put("display", "reply")
                        put("state", "complete")
                        put(
                            "text",
                            "History message number $seq with enough text to occupy a full row.",
                        )
                    }
                }
            )
        host.transcriptPages = { args ->
            val before = args["before"]?.jsonPrimitive?.content?.toLongOrNull()
            when (before) {
                null ->
                    buildJsonObject {
                        put("threadId", thread)
                        put("items", pageItems(51..70))
                        put("before", 51)
                    }
                51L ->
                    buildJsonObject {
                        put("threadId", thread)
                        put("items", pageItems(26..50))
                        put("before", 26)
                    }
                else ->
                    buildJsonObject {
                        put("threadId", thread)
                        put("items", pageItems(1..25))
                    }
            }
        }
        val key = open(thread)
        // Reload with our paged responder in case connect() prefetched the default page.
        resynced(key)
        assertEquals(51L, model.store.transcript(key).before)
        // Scroll to the top so "Load earlier" is visible above hist-51 (hist-51 has a positive top
        // offset).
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
        assertTrue(
            "expected hist-51 visible, got $shownTags (topBefore=$topBefore)",
            51 in shownTags,
        )
        val topAfter = firstRow.assertIsDisplayed().getBoundsInRoot().top.value
        assertEquals(topBefore, topAfter, 4f)

        // Now delay the next earlier page and scroll down to the newest message before it
        // completes;
        // completion must not yank the viewport back up to hist-26.
        compose.onNode(hasScrollToIndexAction()).performScrollToIndex(0)
        compose.onNodeWithTag("load-earlier").assertIsDisplayed()
        host.holdTranscriptPages = true
        compose.onNodeWithTag("load-earlier").performClick()
        settled { host.heldTranscriptPages.isNotEmpty() }
        compose.onNode(hasScrollToIndexAction()).performTouchInput {
            swipeUp()
            swipeUp()
            swipeUp()
        }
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
