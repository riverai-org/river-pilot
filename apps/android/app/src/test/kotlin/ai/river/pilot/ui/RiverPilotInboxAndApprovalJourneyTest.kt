package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.NeedPR
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadStore
import android.app.Application
import android.graphics.Bitmap
import android.view.View
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.getBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasProgressBarRangeInfo
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeDown
import java.io.File
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class RiverPilotInboxAndApprovalJourneyTest : RiverPilotJourneyBase() {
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
        assertEquals(
            key.thread to "e1",
            text(acted("dismiss_error"), "id") to text(acted("dismiss_error"), "item"),
        )
        // The host clears the failure, and the card goes with it.
        waitFor("thread-recovery", present = false)
        val historicalError = compose.onNodeWithTag("error-e1")
        historicalError.performScrollTo().assertIsDisplayed().performTouchInput { longClick() }
        compose.onNodeWithText("Copy the error").performClick()
        val clipboard =
            RuntimeEnvironment.getApplication()
                .getSystemService(android.content.ClipboardManager::class.java)
        assertEquals(
            "The model gateway refused the request",
            clipboard.primaryClip?.getItemAt(0)?.text?.toString(),
        )
    }

    @Test
    fun anAlertShowsInItsThreadUntilItIsDismissed() {
        connect()
        val alert =
            checkNotNull(model.store.hosts.value.first().snapshot?.items?.single { it.isOpenAlert })
        val key = open(alert.threadId)
        compose.onNodeWithTag("alert-${alert.id}").performScrollTo().assertIsDisplayed()
        compose.onNodeWithText("Worktree /tmp/x is dirty; left in place").assertIsDisplayed()
        compose.onNodeWithTag("dismiss-alert-${alert.id}").performClick()
        assertEquals(
            key.thread to alert.id,
            text(acted("dismiss_alert"), "id") to text(acted("dismiss_alert"), "item"),
        )
        waitFor("alert-${alert.id}", present = false)
        assertNull(model.store.host(key.host)?.snapshot?.alerts?.get(key.thread))
    }

    @Test
    fun toolDisclosureKeepsTheRequestedPageWhileCollapsed() {
        connect()
        val key = open(host.runningThread)
        val item =
            model.store.host(key.host)!!.snapshot!!.items.single {
                it.threadId == key.thread && it.isToolInFlight
            }
        host.publishToolHeader(item.copy(tool = checkNotNull(item.tool).copy(outputBytes = 6L)))
        settled {
            model.store.transcript(key).items.any { it.id == item.id && it.tool?.outputBytes == 6L }
        }
        compose.onNodeWithTag("work-${item.id}").performClick()
        compose.onNodeWithContentDescription("Open work details").performScrollTo().performClick()
        compose.onNodeWithTag("composer").assertExists()
        compose.onNodeWithContentDescription("Close work details").assertIsDisplayed()
        val details = compose.onNodeWithTag("work-details")
        val partialTop = details.getBoundsInRoot().top
        compose
            .onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.Expand))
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
        settled { compose.onAllNodesWithText("abc").fetchSemanticsNodes().isNotEmpty() }
        more.performClick()
        settled { host.bodyReads.size == 2 }
        assertEquals(
            listOf("0", "3"),
            host.bodyReads.map {
                it.getValue("args").jsonObject.getValue("offset").jsonPrimitive.content
            },
        )
        host.finishBody("def", next = null)
        settled { compose.onAllNodesWithText("abcdef").fetchSemanticsNodes().isNotEmpty() }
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
        val call =
            checkNotNull(
                model.store.host(key.host)?.snapshot?.items?.single {
                    it.threadId == key.thread && it.isToolInFlight
                }
            )
        compose.onNodeWithTag("work-${call.id}").performClick()
        compose.onNodeWithContentDescription("Open work details").performScrollTo().performClick()
        compose.onNodeWithTag("cancel-tool-${call.id}").performScrollTo().performClick()
        assertEquals(
            key.thread to call.id,
            text(acted("cancel_tool"), "id") to text(acted("cancel_tool"), "call"),
        )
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
        settled {
            compose
                .onAllNodesWithText("Stopped 2 threads.", substring = true)
                .fetchSemanticsNodes()
                .isNotEmpty()
        }

        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("resume-all").performClick()
        acted("resume_all")
    }

    @Test
    fun needsYouShowsWhatElseWaitsAndDismissalIsTheHosts() {
        connect()
        fun need(id: String, kind: String, title: String) =
            Need(
                id = id,
                kind = kind,
                title = title,
                threadId = host.waitingThread,
                threadTitle = host.waitingTitle,
                since = "2026-10-19T17:00:00.000Z",
                version = "v1",
            )
        host.publishNeeds(
            listOf(
                need("decision", "decision", "Pin the roots or the leaf?")
                    .copy(
                        declaredKind = "decision",
                        questionId = "q1",
                        priority = "p1",
                        blockedOn = "Choose a pin",
                        context = "Both chains verify today.",
                        recommendation = "Roots",
                    ),
                need("pr", "pr_approval", "Add integration coverage")
                    .copy(
                        declaredKind = "pr_approval",
                        action = "merge",
                        url = "https://github.com/example/river-pilot/pull/12",
                        pr =
                            NeedPR(
                                url = "https://github.com/example/river-pilot/pull/12",
                                number = 12,
                            ),
                    ),
                need("action", "decision", "Rotate the staging key")
                    .copy(
                        declaredKind = "action",
                        priority = "p3",
                        action = "Update credentials",
                        context = "The current key expires soon.",
                        url = "https://example.com/instructions",
                        body = "1. Open the vault\n2. Rotate",
                    ),
            )
        )
        settled { model.store.needs.value[host.id]?.needs?.size == 3 }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("needs-inbox").performClick()

        // The decision is its question's row, with what the thread said about it.
        compose.onNodeWithTag("inbox-q1").assertIsDisplayed().performClick()
        compose.onNodeWithContentDescription("Priority P1").assertIsDisplayed()
        compose.onNodeWithText("Choose a pin").assertIsDisplayed()
        compose.onNodeWithText("Both chains verify today.").assertIsDisplayed()
        compose.onNodeWithText("Recommended: Roots").assertIsDisplayed()
        compose.onNodeWithTag("needs-all").performClick()
        compose.onNodeWithTag("need-decision").assertDoesNotExist()

        // The list composes only what is on screen: bring each card into view before using it.
        fun reveal(tag: String) =
            compose.onNode(hasScrollToNodeAction()).performScrollToNode(hasTestTag(tag))
        fun listed(id: String) =
            model.store.needs.value[host.id]?.needs?.firstOrNull { it.id == id }

        reveal("need-pr")
        compose.onNodeWithTag("need-pr").assertIsDisplayed().performClick()
        compose.onNodeWithText("PR · merge").assertIsDisplayed()
        compose.onNodeWithTag("open-need-pr").assertIsEnabled()
        compose.onNodeWithTag("complete-need-pr").assertDoesNotExist()

        // Done resolves an action; the host takes it off the list.
        compose.onNodeWithTag("needs-all").performClick()
        reveal("need-action")
        compose.onNodeWithTag("need-action").performClick()
        compose.onNodeWithContentDescription("Priority P3").assertIsDisplayed()
        compose.onNodeWithText("P3").assertDoesNotExist()
        compose.onNodeWithText("Action", substring = true).assertIsDisplayed()
        compose.onNodeWithText("Update credentials").assertIsDisplayed()
        compose.onNodeWithText("The current key expires soon.").assertIsDisplayed()
        compose.onNodeWithText("Open the vault").assertIsDisplayed()
        compose.onNodeWithTag("open-need-action").assertIsEnabled()
        val done = compose.onNodeWithTag("complete-need-action")
        val dismiss = compose.onNodeWithTag("dismiss-need-action")
        accessibleTarget(done)
        accessibleTarget(dismiss)
        assertTrue(dismiss.getBoundsInRoot().right < done.getBoundsInRoot().left)
        done.performClick()
        assertNull(host.acted("dismiss_need"))
        assertEquals(
            listOf(host.waitingThread, "action", "v1"),
            listOf("id", "need", "version").map { text(acted("complete_need"), it) },
        )
        settled { listed("action") == null }

        // Dismissed, the card moves under Dismissed, and Restore puts it back.
        // The PR is the next surviving request, already focused after the action completed.
        waitFor("dismiss-need-pr")
        compose.onNodeWithTag("dismiss-need-pr").performClick()
        acted("dismiss_need")
        settled { listed("pr")?.dismissed == true }
        compose.waitForIdle()
        compose.onNodeWithTag("dismiss-need-pr").assertDoesNotExist()
        compose.onNodeWithTag("needs-all").performClick()
        reveal("needs-dismissed")
        val history = compose.onNodeWithTag("needs-dismissed")
        val restore = compose.onNodeWithTag("restore-need-pr")
        accessibleTarget(history)
        restore.assertDoesNotExist()
        history.assertTextContains("Dismissed (1)").performClick()
        reveal("restore-need-pr")
        accessibleTarget(restore)
        history.assertTextContains("Dismissed (1)").performClick()
        restore.assertDoesNotExist()
        assertNull(host.acted("restore_need"))
        history.performClick()
        reveal("restore-need-pr")
        restore.performClick()
        val restored = acted("restore_need")
        assertEquals(
            listOf(host.waitingThread, "pr", "v1"),
            listOf("id", "need", "version").map { text(restored, it) },
        )
        settled { listed("pr")?.dismissed == false }
        compose.waitForIdle()
        reveal("need-pr")
        compose.onNodeWithTag("needs-dismissed").assertDoesNotExist()
        compose.onNodeWithTag("need-pr").performClick()
        compose.onNodeWithTag("dismiss-need-pr").assertIsEnabled()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun aPictureInAReplyIsReadFromTheThreadsFolderOnItsMac() {
        connect()
        val key = open(host.runningThread)
        val cwd = checkNotNull(model.store.host(key.host)?.thread(key.thread)?.cwd)
        host.publishItem(
            key.thread,
            "with-chart",
            "assistant",
            "The run finished.\n\n![Loss curve](out/chart.png)",
            30,
        )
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
        host.publishItem(
            key.thread,
            "with-chart",
            "assistant",
            "The run finished.\n\n![Loss curve](out/chart.png)\n\n![Saved plan](/data/attachments/ab12.png)",
            30,
        )
        // Without the thread's folder, `out/chart.png` would be read from the computer's own:
        // another file, or none.
        waitFor("picture-unread")
        compose.onNodeWithTag("picture-unread").assertTextContains("Loss curve")
        // A path from the root needs no folder.
        waitFor("picture")
        assertEquals(listOf("/data/attachments/ab12.png"), host.imageReads.map { text(it, "path") })
        // And neither the menu nor the composer offers a model picker: the settings it would send
        // back are not known either.
        compose.onNodeWithTag("composer").performClick()
        compose.waitForIdle()
        compose.onNodeWithTag("composer-model").assertDoesNotExist()
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithTag("thread-model").assertDoesNotExist()
    }

    @Test
    @Config(qualifiers = "ar-rXB-ldrtl-w411dp-h891dp")
    fun anApprovalStaysPendingAcrossTheInboxAndThreadUntilTheHostResolvesIt() {
        connect()
        val resources = RuntimeEnvironment.getApplication().resources
        assertEquals(View.LAYOUT_DIRECTION_RTL, resources.configuration.layoutDirection)
        openInbox()
        compose.onNodeWithTag("inbox-ap1").performClick()
        val allow = compose.onNodeWithTag("approve")
        val deny = compose.onNodeWithTag("deny")
        allow.assertTextEquals(resources.getString(R.string.approval_allow))
        deny.assertTextEquals(resources.getString(R.string.approval_deny))
        val allowBounds = allow.getBoundsInRoot()
        val denyBounds = deny.getBoundsInRoot()
        assertTrue(allowBounds.right < denyBounds.left)
        assertEquals(
            (denyBounds.right - denyBounds.left).value,
            (allowBounds.right - allowBounds.left).value,
            1f,
        )
        allow.performClick()
        settled { host.approvals.isNotEmpty() }
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        val heading = compose.onNodeWithText(resources.getString(R.string.approval_heading))
        assertTrue(heading.fetchSemanticsNode().config.contains(SemanticsProperties.Heading))
        allow.assertIsNotEnabled().assertTextEquals(resources.getString(R.string.request_sending))
        deny.assertIsNotEnabled()
        compose.onNodeWithTag("back").performClick()
        compose.onNodeWithTag("needs-focus").assertIsDisplayed()
        deny.assertIsNotEnabled()
        host.resolveRequest("ap1")
        host.finishApproval()
        settled { model.store.approvals.pending.value.isEmpty() }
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
        compose.onNodeWithTag("inbox-ap1").performClick()
        val allow = compose.onNodeWithTag("approve")
        val deny = compose.onNodeWithTag("deny")
        fun waitsWith(message: String) {
            settled { compose.onAllNodesWithText(message).fetchSemanticsNodes().isNotEmpty() }
            allow.assertIsNotEnabled()
            deny.assertIsEnabled()
            compose.onNodeWithTag("approval-load-ap1").assertHasClickAction()
        }
        val name = model.store.host(host.id)!!.name
        compose
            .onNodeWithTag("approval-computer-ap1")
            .assertTextEquals(resources.getString(R.string.approval_on_computer, name))
        waitsWith(resources.getString(R.string.approval_cut_loading))

        host.cutRequest("ap1", full.take(12), textBytes = ThreadStore.AUTO_TEXT_BYTES + 1)
        waitsWith(
            resources.getString(
                R.string.approval_cut_too_long,
                (ThreadStore.AUTO_TEXT_BYTES + 1 + 1023) / 1024,
            )
        )

        host.cutRequest("ap1", full, textBytes = null)
        settled { compose.onAllNodesWithTag("approval-wait-ap1").fetchSemanticsNodes().isEmpty() }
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
        settled {
            compose
                .onAllNodesWithText(resources.getString(R.string.approval_cut_loading))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        compose.onNodeWithTag("approve").assertIsNotEnabled()
        // The computer serves no turns, so it has no read of the rest: the button asks it again.
        assertEquals(false, model.store.host(host.id)!!.turns)
        host.relist("ap1", full)
        val snapshots = host.snapshotReads
        compose.onNodeWithTag("approval-load-ap1").performClick()
        settled { compose.onAllNodesWithTag("approval-wait-ap1").fetchSemanticsNodes().isEmpty() }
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
        settled {
            compose
                .onAllNodesWithText(resources.getString(R.string.approval_cut_loading))
                .fetchSemanticsNodes()
                .isNotEmpty()
        }
        host.relist("ap1", full)
        host.holdSnapshots = true
        val snapshots = host.snapshotReads
        compose.onNodeWithTag("approval-load-ap1").performClick()
        settled {
            host.snapshotReads == snapshots + 1 && model.store.host(host.id)?.syncing == true
        }
        // The first answer is on its way: a second tap must not ask again and discard it.
        compose.onNodeWithTag("approval-load-ap1").performClick()
        compose.waitForIdle()
        host.releaseSnapshots()
        settled { compose.onAllNodesWithTag("approval-wait-ap1").fetchSemanticsNodes().isEmpty() }
        assertEquals(snapshots + 1, host.snapshotReads)
        compose.onNodeWithTag("approve").assertIsEnabled()
    }

    @Test
    fun aCutTranscriptCopyOfARequestTheComputerNoLongerListsOffersNoAllow() {
        connect()
        // The page holds the request cut short; the computer's current list no longer has it.
        host.listOnlyOnPages("ap1", host.approvalText.take(12), textBytes = 2048)
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.snapshot?.items?.none { it.id == "ap1" } == true }
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        settled { model.store.transcript(key).items.any { it.id == "ap1" && it.textBytes != null } }
        assertTrue(
            compose
                .onAllNodesWithText(host.approvalText.take(12), substring = true)
                .fetchSemanticsNodes()
                .isNotEmpty()
        )
        compose.onNodeWithTag("approve").assertDoesNotExist()
        compose.onNodeWithTag("deny").assertDoesNotExist()
    }

    @Test
    fun anApprovalNamesItsComputerWithOnlyOneComputerPaired() {
        connect()
        val resources = RuntimeEnvironment.getApplication().resources
        assertEquals(1, model.store.hosts.value.size)
        openInbox()
        compose.onNodeWithTag("inbox-ap1").performClick()
        val name = model.store.host(host.id)!!.name
        compose
            .onNodeWithTag("approval-computer-ap1")
            .assertTextEquals(resources.getString(R.string.approval_on_computer, name))
        val key = ThreadKey(host.id, host.approvalThread)
        compose.runOnIdle { model.open(key) }
        compose
            .onNodeWithTag("approval-computer-ap1")
            .assertTextEquals(resources.getString(R.string.approval_on_computer, name))
        compose.onNodeWithTag("approve").assertIsEnabled()
    }

    private fun inboxSpinner() = compose.onNode(hasProgressBarRangeInfo(ProgressBarRangeInfo.Indeterminate))

    @Test
    fun pullingTheInboxKeepsCardsStillUntilTheNeedsReply() {
        connect()
        openInbox()
        settled { host.id in model.store.needsCurrent.value }
        val card = compose.onNodeWithTag("inbox-ap1")
        val top = card.assertIsDisplayed().getBoundsInRoot().top
        host.holdNeeds = true
        compose.onNodeWithTag("needs-list").performTouchInput { swipeDown() }
        settled { host.heldNeeds.isNotEmpty() }
        inboxSpinner().assertIsDisplayed()
        compose.onNodeWithTag("inbox-unavailable").assertDoesNotExist()
        compose.onAllNodesWithTag("needs-offline").assertCountEquals(0)
        assertEquals(top, card.assertIsDisplayed().getBoundsInRoot().top)

        host.failHeldNeeds()
        waitFor("inbox-unavailable")
        inboxSpinner().assertDoesNotExist()
        host.holdNeeds = false
        compose.onNodeWithText(RuntimeEnvironment.getApplication().getString(R.string.inbox_retry)).performClick()
        settled { host.id in model.store.needsCurrent.value }
        inboxSpinner().assertDoesNotExist()
        compose.onNodeWithTag("inbox-unavailable").assertDoesNotExist()
        card.assertIsDisplayed()
    }

    @Test
    fun theInboxConfirmsEmptyOnlyAfterEveryKnownHostHasRefreshed() {
        connect()
        host.holdSecondSnapshot = true
        host.publishMacs(includeSecond = true)
        openInbox()
        settled { model.store.hosts.value.any { it.id != host.id && it.syncing } }
        inboxSpinner().assertIsDisplayed()
        compose.onNodeWithTag("inbox-unavailable").assertDoesNotExist()
        compose.onNode(hasScrollToIndexAction()).performScrollToNode(hasTestTag("inbox-ap1"))
        compose.onNodeWithTag("inbox-ap1").assertIsDisplayed()
        host.resolveRequest("ap1")
        host.resolveRequest("q1")
        host.publishMacs(includeSecond = false)
        settled {
            model.store.hosts.value.any { it.id != host.id && !it.online } &&
                model.store.host(host.id)?.snapshot?.items?.none { it.isPendingRequest } == true
        }
        compose.onNodeWithTag("inbox-unavailable").assertIsDisplayed()
        compose.onNodeWithTag("inbox-empty").assertDoesNotExist()
        host.holdSecondSnapshot = false
        host.publishMacs(includeSecond = true)
        settled {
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
        fun waitForEmpty() = settled {
            compose.onAllNodesWithTag("inbox-empty").fetchSemanticsNodes().size == 1
        }
        waitForEmpty()
        empty.assertIsDisplayed()

        host.holdNeeds = true
        host.publishNeeds(emptyList())
        settled { host.heldNeeds.isNotEmpty() }
        inboxSpinner().assertIsDisplayed()
        compose.onNodeWithTag("inbox-unavailable").assertDoesNotExist()
        empty.assertDoesNotExist()

        host.failHeldNeeds()
        settled { model.store.error.value != null }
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
        fun markUnread(stage: String) {
            compose.onNodeWithContentDescription("Thread options").performClick()
            compose.onNodeWithText("Mark as unread").performClick()
            settled(stage) { host.heldMarks.isNotEmpty() }
        }

        host.holdMarkUnread = true
        host.publishUnread(key.thread, true)
        settled("the initial unread event arrives") { unread() }
        compose.runOnIdle { model.open(key) }
        settled("opening the thread acknowledges the initial unread event") { !unread() }
        markUnread("the host receives the first unread action")
        // The host can publish the change before it confirms the menu action.
        host.publishUnread(key.thread, true)
        settled("the change is visible before the RPC result") { unread() }
        compose.onNodeWithContentDescription("Updating read status").assertIsDisplayed()
        compose.onNodeWithTag("settings").assertIsDisplayed().assertHasClickAction()
        host.finishMark()
        settled("the confirmed change returns to the previous screen") { model.route == null }
        assertTrue(unread())
        assertEquals(listOf(false, true), host.readChanges.toList())

        compose.runOnIdle { model.open(key) }
        settled("reopening the thread acknowledges the reminder") { !unread() }
        markUnread("the host receives the unread action it will reject")
        host.finishMark(error = "Read state could not be updated")
        settled("the rejected change reaches the store") { model.store.error.value != null }
        compose.onNodeWithContentDescription("Thread options").assertIsDisplayed()
        assertEquals(key, model.route)
        host.publishUnread(key.thread, true)
        settled("new unread activity is acknowledged after the rejection") {
            host.readChanges.size >= 5 && !unread()
        }
        assertEquals(listOf(false, true, false, true, false), host.readChanges.toList())

        // The change reached the host even when its RPC result was lost.
        markUnread("the host receives the unread action whose result times out")
        host.publishUnread(key.thread, true)
        settled("the host echoes the change before timing out") { unread() }
        host.finishMark(error = "Response timed out")
        settled("the echoed change survives a lost RPC result") { model.route == null }
        assertTrue(unread())

        compose.runOnIdle { model.open(key) }
        settled("reopening the thread acknowledges the echoed change") { !unread() }
        markUnread("the host receives the unread action before navigation")
        val other = ThreadKey(host.id, host.waitingThread)
        compose.runOnIdle { model.open(other) }
        settled("the destination transcript is loaded") { model.store.transcript(other).loaded }
        host.finishMark()
        val marker = "after-unread-result"
        host.publishItem(other.thread, marker, "assistant", "Ready for review", 100)
        settled("the destination receives the event following the RPC result") {
            model.store.transcript(other).items.any { it.id == marker }
        }
        compose.waitForIdle()
        assertEquals(other, model.route)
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
        for (name in listOf("Threads", "Documents", "Pull requests", "Search")) {
            val tab =
                compose.onNode(
                    hasContentDescription(name) and
                        hasAnyAncestor(hasTestTag("floating-navigation"))
                )
            accessibleTarget(tab)
            val semantics = tab.fetchSemanticsNode().config
            assertEquals(Role.Tab, semantics[SemanticsProperties.Role])
            assertTrue(
                semantics
                    .getOrElseNullable(SemanticsProperties.Text) { null }
                    .orEmpty()
                    .none { it.text == name }
            )
            tab.performClick().assertIsSelected()
        }
        val preview = File(File("build/reports/navigation").apply { mkdirs() }, "floating-dock.png")
        preview.outputStream().use {
            compose
                .onRoot()
                .captureToImage()
                .asAndroidBitmap()
                .compress(Bitmap.CompressFormat.PNG, 100, it)
        }
        message.performClick()
        compose.onNodeWithTag("new-message-text").assertIsDisplayed()
    }
}
