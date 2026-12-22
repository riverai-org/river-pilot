package ai.river.pilot.ui

import ai.river.pilot.ThreadAlertChoice
import ai.river.pilot.kit.HostedPR
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.cleanHostDisplayName
import android.app.Application
import androidx.compose.ui.graphics.toPixelMap
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.unit.dp
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@GraphicsMode(GraphicsMode.Mode.NATIVE)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ThreadParityJourneyTest : RiverPilotJourneyBase() {
    private fun menu(id: String) {
        compose
            .onNodeWithTag("thread-$id")
            .performScrollTo()
            .performSemanticsAction(SemanticsActions.OnLongClick)
    }

    private fun titleEdits(enabled: Boolean) {
        host.snapshotOverride = { _, base ->
            val caps =
                base.getValue("capabilities").jsonObject + ("titleEdits" to JsonPrimitive(enabled))
            JsonObject(base + ("capabilities" to JsonObject(caps)))
        }
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.snapshot?.capabilities?.titleEdits == enabled }
    }

    @Test
    fun appearanceAndSidebarControlTheSameRequestCount() {
        connect()
        waitFor("needs-inbox-open")
        compose.runOnIdle { model.showSettings = true }
        compose.onNodeWithTag("settings-appearance").performScrollTo().performClick()
        val setting = compose.onNodeWithTag("settings-show-request-pill")
        setting.performScrollTo().assertIsOn().performClick()
        setting.assertIsOff()
        compose.runOnIdle { model.showSettings = false }
        compose.onNodeWithTag("needs-inbox-open").assertDoesNotExist()
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("show-request-pill").performScrollTo().assertIsOff().performClick()
        waitFor("needs-inbox-open")
        compose.runOnIdle { model.showSettings = true }
        compose.onNodeWithTag("settings-appearance").performScrollTo().performClick()
        setting.performScrollTo().assertIsOn()
        compose.onNodeWithTag("fold-idle-threads").performScrollTo().assertIsDisplayed()
    }

    @Test
    fun notificationsFromTheRowAndChatShareThePairedOwnersChoices() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        menu(key.thread)
        val alerts = compose.onNodeWithTag("row-thread-alerts")
        alerts.assertHeightIsAtLeast(48.dp).assertTextContains("Default").performClick()
        compose.onNodeWithTag("thread-alert-Default").assertIsSelected()
        compose.onNodeWithTag("thread-alert-back").performClick()
        compose.onNodeWithTag("thread-alert-Default").assertDoesNotExist()
        compose.onNodeWithText("Peek latest").assertIsDisplayed()
        alerts.performClick()
        compose.onNodeWithTag("thread-alert-Mute").assertHeightIsAtLeast(48.dp).performClick()
        alerts.assertDoesNotExist()
        assertNull(model.route)
        assertEquals(ThreadAlertChoice.Mute, model.alerts.choice(key))
        assertEquals(
            ThreadAlertChoice.Default,
            model.alerts.choice(ThreadKey(host.id, host.waitingThread)),
        )
        assertNull(model.alerts.choice(ThreadKey(host.secondHost, key.thread)))
        open(key.thread)
        compose.onNodeWithTag("thread-menu").performClick()
        compose
            .onNodeWithTag("menu-thread-alerts")
            .performScrollTo()
            .assertTextContains("Mute")
            .performClick()
        compose.onNodeWithTag("thread-alert-Mute").assertIsSelected()
        compose.onNodeWithTag("thread-alert-Always").performClick()
        assertEquals(ThreadAlertChoice.Always, model.alerts.choice(key))
        assertFalse(model.alerts.enabled)
    }

    @Test
    fun notificationChoicesStayOpenWhenTheHostDisconnects() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        menu(key.thread)
        compose.onNodeWithTag("row-thread-alerts").performClick()
        compose.onNodeWithTag("thread-alert-Default").assertIsSelected()
        host.publishOffline()
        settled { model.store.host(host.id)?.online == false }
        compose.onNodeWithTag("thread-alert-Mute").performClick()
        assertEquals(ThreadAlertChoice.Mute, model.alerts.choice(key))
    }

    @Test
    fun threadTapTicksOnceAndRemoteUpdatesAreSilent() {
        connect()
        val thread = host.runningThread
        val row = compose.onNodeWithTag("thread-$thread").performScrollTo()
        assertTrue(haptics.isEmpty())
        row.performClick()
        waitFor("thread-heading")
        host.publishItem(thread, "incoming", "assistant", "Updated", 101)
        waitFor("assistant-incoming")
        assertEquals(listOf(HapticFeedbackType.VirtualKey), haptics)
    }

    @Test
    fun holdingAThreadPlaysOnlyTheLongPressAndDoesNotOpenIt() {
        connect()
        val row = compose.onNodeWithTag("thread-${host.runningThread}").performScrollTo()
        row.performTouchInput { longClick() }
        waitFor("row-thread-alerts")
        assertEquals(listOf(HapticFeedbackType.LongPress), haptics)
        assertNull(model.route)
    }

    @Test
    fun warpRowsCollapseAndExpandContinuouslyAndCanReverse() {
        connect()
        val warp = requireNotNull(model.store.host(host.id)?.thread(host.runningThread)?.warp)
        val header = compose.onNodeWithTag("collapse-$warp")
        val first = compose.onNodeWithTag("thread-${host.runningThread}")
        val second = compose.onNodeWithTag("thread-${host.waitingThread}")
        val firstBounds = first.fetchSemanticsNode().boundsInRoot
        val secondBounds = second.fetchSemanticsNode().boundsInRoot
        assertEquals(firstBounds.bottom, secondBounds.top, 1f)
        val full = firstBounds.height + secondBounds.height
        fun height(): Float {
            val top = first.fetchSemanticsNode().boundsInRoot
            val bottom = second.fetchSemanticsNode().boundsInRoot
            // The leading edge of each visible row is fixed, and only one row can be clipped.
            if (top.height > 0) assertEquals(firstBounds.top, top.top, 1f)
            if (bottom.height > 0) {
                assertEquals(firstBounds.height, top.height, 1f)
                assertEquals(secondBounds.top, bottom.top, 1f)
            }
            return top.height + bottom.height
        }
        compose.mainClock.autoAdvance = false
        fun toggle() {
            header.performSemanticsAction(SemanticsActions.OnClick)
            compose.runOnUiThread {
                androidx.compose.runtime.snapshots.Snapshot.sendApplyNotifications()
            }
            compose.mainClock.advanceTimeByFrame()
            compose.waitForIdle()
        }
        fun bottomStroke(visible: Float) =
            compose.onNodeWithTag("thread-list").let { list ->
                val bounds = list.fetchSemanticsNode().boundsInRoot
                val head = header.fetchSemanticsNode().boundsInRoot
                val pixels = list.captureToImage().toPixelMap()
                pixels[
                    (head.center.x - bounds.left).toInt(),
                    (head.bottom + visible - bounds.top).toInt() - 1]
            }
        toggle()
        compose.mainClock.advanceTimeBy(96)
        val shrinking = height()
        assertTrue("row during collapse: $shrinking of $full", shrinking > 0 && shrinking < full)
        compose.mainClock.advanceTimeBy(300)
        first.assertDoesNotExist()
        second.assertDoesNotExist()
        val closedStroke = bottomStroke(0f)
        assertNotEquals(bottomStroke(-2f), closedStroke)
        toggle()
        assertEquals(closedStroke, bottomStroke(height()))
        compose.mainClock.advanceTimeBy(96)
        val growing = height()
        assertEquals(closedStroke, bottomStroke(growing))
        assertTrue("row during expansion: $growing of $full", growing > 0 && growing < full)
        toggle()
        compose.mainClock.advanceTimeBy(96)
        assertTrue(height() < growing)
        compose.mainClock.advanceTimeBy(300)
        first.assertDoesNotExist()
        second.assertDoesNotExist()
        compose.mainClock.autoAdvance = true
        header.performClick()
        assertEquals(full, height(), 1f)
        val cycle = listOf(HapticFeedbackType.ToggleOff, HapticFeedbackType.ToggleOn)
        assertEquals(cycle + cycle, haptics)
    }

    @Test
    fun warpMenuFocusesItsNameAndSavesToThatWarp() {
        connect()
        val warp = requireNotNull(model.store.host(host.id)?.thread(host.runningThread)?.warp)
        compose.onNodeWithTag("new-in-$warp").assertIsDisplayed()
        compose.onNodeWithTag("collapse-$warp").performSemanticsAction(SemanticsActions.OnLongClick)
        compose.onNodeWithText("Arrange warps…").assertIsDisplayed()
        compose.onNodeWithText("Rename warp…").performClick()
        val field = compose.onNodeWithTag("warp-name-$warp")
        field.assertIsFocused().performTextReplacement("  Shortlist  ")
        compose.onNodeWithText("Done").performClick()
        val action = acted("update_warp")
        assertEquals(warp, text(action, "warp"))
        assertEquals("Shortlist", text(action, "name"))
        assertEquals(host.id, host.actionCalls.single { it.second == action }.first)
        waitFor("warp-name-$warp", present = false)
    }

    @Test
    fun emptyBacklogExplainsTheActiveRowAction() {
        connect()
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithText("Backlog").performScrollTo().performClick()
        compose.onNodeWithTag("threads-empty").assertIsDisplayed()
        val action = placementLabel(Placement.Backlog)
        compose.onNodeWithText(action, substring = true).assertIsDisplayed()
        compose.onNodeWithTag("show-active").performClick()
        menu(host.waitingThread)
        compose.onNodeWithText(action).performScrollTo().assertIsEnabled()
    }

    @Test
    fun rowsCountOpenControlsSeparatelyFromAlertsAndAnnounceTheOwnersPullRequest() {
        connect()
        settled { model.dashboard.snapshots.value.containsKey(host.id) }
        fun state(id: String) =
            compose
                .onNodeWithTag("thread-$id")
                .fetchSemanticsNode()
                .config[SemanticsProperties.StateDescription]
        assertTrue(state(host.waitingThread).contains("Pull request 12, Ready to merge"))
        assertTrue(state(host.waitingThread).contains("1 waiting"))
        assertFalse(state(host.approvalThread).contains("Pull request"))
        assertTrue(state(host.approvalThread).contains("1 waiting"))
        compose
            .onNode(
                hasAnyAncestor(hasTestTag("thread-${host.approvalThread}")) and hasText("1"),
                useUnmergedTree = true,
            )
            .assertIsDisplayed()
        host.resolveRequest("ap1")
        host.resolveRequest("q1")
        settled { model.store.host(host.id)?.snapshot?.items?.none { it.isPendingRequest } == true }
        assertFalse(state(host.approvalThread).contains("waiting"))
        assertFalse(state(host.waitingThread).contains("waiting"))
        assertTrue(state(host.waitingThread).contains("Pull request 12"))

        val id = host.approvalThread
        val row = checkNotNull(model.store.host(host.id)?.thread(id))
        host.publishThread(
            id,
            Json.encodeToJsonElement(row.copy(placement = Placement.Retired)).jsonObject,
        )
        settled { model.store.host(host.id)?.thread(id)?.placement == Placement.Retired }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithText("Retired").performScrollTo().performClick()
        waitFor("thread-$id")
        assertTrue(state(id).contains("Retired"))
        assertFalse(state(id).contains("waiting"))
    }

    @Test
    fun newestPRIsScopedByThreadOwnerNotDashboardSource() {
        connect()
        settled { model.dashboard.snapshots.value.containsKey(host.id) }
        val pr = model.dashboard.snapshots.value.getValue(host.id).prs.single()
        val newer =
            pr.copy(
                number = 14,
                threadHost = host.secondHost,
                lastCheckedAt = "2026-10-01T10:00:00Z",
            )
        val first = pr.copy(url = "https://github.com/a/project/pull/2", lastCheckedAt = null)
        val rows =
            listOf(
                HostedPR(host.id, newer),
                HostedPR(host.secondHost, pr),
                HostedPR(host.id, pr),
                HostedPR(host.id, first),
            )
        val grouped = openThreadPRs(rows)
        assertEquals(listOf(newer), grouped[ThreadKey(host.secondHost, pr.threadId)])
        assertEquals(listOf(first, pr), grouped[ThreadKey(host.id, pr.threadId)])
        val unavailable =
            newer.copy(checkUnavailable = true, lastCheckedAt = "2026-10-02T10:00:00Z")
        val failed = openThreadPRs(rows + HostedPR(host.id, unavailable))
        assertTrue(
            failed.getValue(ThreadKey(host.secondHost, pr.threadId)).single().checkUnavailable
        )
        assertFalse(failed.getValue(ThreadKey(host.id, pr.threadId)).any { it.checkUnavailable })
    }

    @Test
    fun peekNonWaitingThreadDoesNotOpenItOrMarkItReadAndWorksOffline() {
        connect()
        val key = ThreadKey(host.id, host.runningThread)
        host.publishUnread(key.thread, true)
        settled { model.store.host(host.id)?.thread(key.thread)?.unread == true }
        menu(key.thread)
        compose.onNodeWithText("Rename…").assertDoesNotExist()
        compose.onNodeWithText("Peek latest").performClick()
        waitFor("thread-peek")
        settled { model.store.transcript(key).loaded }
        host.publishItem(key.thread, "preview", "assistant", "Latest update", 201)
        settled { model.store.transcript(key).items.any { it.id == "preview" } }
        compose.onNodeWithText("Latest update").assertIsDisplayed()
        compose.onNodeWithTag("peek-close").performClick()
        waitFor("thread-peek", present = false)
        assertNull(model.route)
        assertTrue(host.actions.isEmpty())
        assertTrue(model.store.host(host.id)?.thread(key.thread)?.unread == true)
        host.publishOffline()
        settled { model.store.host(host.id)?.online == false }
        val cached = compose.onNodeWithTag("thread-${key.thread}")
        cached.assertIsDisplayed()
        assertFalse(hasText("Offline", substring = true).matches(cached.fetchSemanticsNode()))
        assertEquals(
            "Offline, Unread",
            cached.fetchSemanticsNode().config[SemanticsProperties.StateDescription],
        )
        menu(key.thread)
        compose.onNodeWithText("Mark as read").assertDoesNotExist()
        compose.onNodeWithText("Stop").assertDoesNotExist()
        compose.onNodeWithText("Peek latest").performClick()
        waitFor("thread-peek")
        compose.onNodeWithText("Latest update").assertIsDisplayed()
        compose.onNodeWithTag("peek-open-thread").performClick()
        settled { model.route == key }
    }

    @Test
    @Config(qualifiers = "w1000dp-h850dp")
    fun closingPeekDoesNotReleaseTheSplitDetailsTranscript() {
        connect()
        val key = open(host.runningThread)
        compose.runOnIdle { model.store.setWorkDetailAnchor(key, "work", "step") }
        menu(key.thread)
        compose.onNodeWithText("Peek latest").performClick()
        waitFor("thread-peek")
        compose.onNodeWithTag("peek-close").performClick()
        waitFor("thread-peek", present = false)
        assertEquals("step", model.store.workDetailAnchor(key, "work"))
        assertEquals(key, model.route)

        // Switching the detail to the previewed thread transfers retention to the chat.
        val next = ThreadKey(host.id, host.waitingThread)
        menu(next.thread)
        compose.onNodeWithText("Peek latest").performClick()
        waitFor("thread-peek")
        settled { model.store.transcript(next).loaded }
        open(next.thread)
        compose.runOnIdle { model.store.setWorkDetailAnchor(next, "work", "second step") }
        compose.onNodeWithTag("peek-close").performClick()
        waitFor("thread-peek", present = false)
        assertEquals("second step", model.store.workDetailAnchor(next, "work"))
        assertEquals(next, model.route)
    }

    @Test
    fun archiveKeepsOwnerAndDateButOnlyPairedRowsOfferNotifications() {
        connect()
        val previous =
            requireNotNull(model.store.host(host.id)?.snapshot).threads.first {
                it.placement == Placement.Retired
            }
        val remote =
            previous.copy(id = "remote", title = "Peer work", lastUsedAt = "2023-03-10T12:00:00Z")
        host.snapshotOverride = { target, base ->
            if (target == host.id) base
            else
                JsonObject(
                    base + ("threads" to JsonArray(listOf(Json.encodeToJsonElement(remote))))
                )
        }
        host.publishMacs(includeSecond = true)
        settled { model.store.host(host.secondHost)?.hasCurrentSnapshot == true }
        compose.runOnIdle { model.chooseOrderingHost(ThreadGrouping.ALL_HOSTS) }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithText("Retired").performScrollTo().performClick()
        waitFor("thread-remote")
        val computer = checkNotNull(cleanHostDisplayName(model.store.host(host.secondHost)?.name))
        val metadata =
            compose
                .onNodeWithTag("thread-remote")
                .fetchSemanticsNode()
                .config[SemanticsProperties.Text]
                .last()
                .text
        assertTrue(metadata.startsWith("$computer · "))
        assertTrue(metadata.substringAfter(" · ").any(Char::isDigit))
        compose.onNodeWithTag("restore-remote").assertIsDisplayed()
        compose.onNodeWithContentDescription("Options for Peer work").performClick()
        compose.onNodeWithTag("row-thread-alerts").assertDoesNotExist()
        compose.onNodeWithText("Peek latest").assertIsDisplayed()
    }

    @Test
    fun archiveSearchAndRestoreRemainAvailableAfterPeekAndCancelledRename() {
        connect()
        host.retiredTitle = "old" to "Archived project"
        titleEdits(true)
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithText("Retired").performScrollTo().performClick()
        waitFor("thread-old")
        val computer = checkNotNull(cleanHostDisplayName(model.store.host(host.id)?.name))
        compose.onNodeWithTag("thread-old").assertTextContains(computer)
        compose.onNodeWithTag("archive-search").performTextInput("proj")
        val options = compose.onNodeWithContentDescription("Options for Archived project")
        options.performClick()
        compose.onNodeWithText("Peek latest").performClick()
        waitFor("thread-peek")
        settled { model.store.transcript(ThreadKey(host.id, "old")).loaded }
        compose.onNodeWithTag("peek-close").performClick()
        waitFor("thread-peek", present = false)
        options.performClick()
        compose.onNodeWithTag("row-thread-alerts").performClick()
        compose.onNodeWithTag("thread-alert-Mute").performClick()
        assertEquals(ThreadAlertChoice.Mute, model.alerts.choice(ThreadKey(host.id, "old")))
        options.performClick()
        compose.onNodeWithText("Rename…").performClick()
        compose.onNodeWithTag("rename-field").assertTextContains("Archived project")
        compose.onNodeWithText("Cancel").performClick()
        compose.onNodeWithTag("archive-search").assertTextContains("proj")
        compose.onNodeWithTag("restore-old").assertIsDisplayed()
        assertNull(model.route)
        assertTrue(host.actions.isEmpty())
    }

    @Test
    fun listAndChatPrefillAndSendOnlyChangedTrimmedTitles() {
        connect()
        titleEdits(true)
        val before = checkNotNull(model.store.host(host.id)?.snapshot).threads
        menu(host.waitingThread)
        compose.onNodeWithText("Rename…").performClick()
        val field = compose.onNodeWithTag("rename-field")
        val save = compose.onNodeWithTag("rename-save")
        field.assertTextContains(host.waitingTitle)
        save.assertIsNotEnabled()
        field.performTextReplacement("   ")
        save.assertIsNotEnabled()
        field.performTextReplacement("  Review changes  ")
        save.performClick()
        val sent = acted("set_title")
        assertEquals(host.id, host.actionCalls.single { it.second == sent }.first)
        assertEquals(host.waitingThread, text(sent, "id"))
        assertEquals("Review changes", text(sent, "title"))
        val original = before.single { it.id == host.waitingThread }
        val renamed = original.copy(title = checkNotNull(text(sent, "title")))
        host.publishThread(renamed.id, Json.encodeToJsonElement(renamed).jsonObject)
        settled { model.store.host(host.id)?.thread(renamed.id)?.title == renamed.title }
        val after = checkNotNull(model.store.host(host.id)?.snapshot).threads
        assertEquals(
            before.associate { it.id to if (it == original) renamed.title else it.title },
            after.associate { it.id to it.title },
        )
        compose.onNodeWithTag("thread-${renamed.id}").assertTextContains(renamed.title)
        waitFor("rename-field", present = false)
        assertNull(model.route)
        val key = open(host.runningThread)
        val title = checkNotNull(model.store.host(host.id)?.thread(key.thread)?.title)
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithText("Rename…").performClick()
        field.assertTextContains(title).performTextReplacement("New title")
        save.performClick()
        waitFor("rename-field", present = false)
        val chat = host.actions.filter { text(it, "action") == "set_title" }
        assertEquals(2, chat.size)
        assertEquals(key.thread, text(chat.last(), "id"))
        assertEquals("New title", text(chat.last(), "title"))
    }

    @Test
    fun losingSupportWhileEditingKeepsTheDraftButBlocksSaveAndHidesRename() {
        connect()
        titleEdits(true)
        menu(host.runningThread)
        compose.onNodeWithText("Rename…").performClick()
        compose.onNodeWithTag("rename-field").performTextReplacement("Keep this title")
        compose.onNodeWithTag("rename-save").assertIsEnabled()
        titleEdits(false)
        compose.onNodeWithTag("rename-save").assertIsNotEnabled()
        compose.onNodeWithTag("rename-field").assertTextContains("Keep this title")
        compose.onNodeWithText("Cancel").performClick()
        menu(host.runningThread)
        compose.onNodeWithText("Rename…").assertDoesNotExist()
        compose.onNodeWithText("Peek latest").performClick()
        waitFor("thread-peek")
        compose.onNodeWithTag("peek-open-thread").performClick()
        waitFor("thread-menu")
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithText("Show timestamps").assertIsDisplayed()
        compose.onNodeWithText("Rename…").assertDoesNotExist()
        assertNull(host.acted("set_title"))
    }

    @Test
    fun timestampsStillToggleForBothSidesOfTheConversation() {
        connect()
        val key = open(host.runningThread)
        val at = "2025-05-12T08:10:00Z"
        host.publishItem(key.thread, "out", "user", "Question", 101, at)
        host.publishItem(key.thread, "in", "assistant", "Reply", 102, at)
        waitFor("assistant-in")
        val incoming = compose.onNodeWithTag("age-in")
        incoming.assertDoesNotExist()
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithText("Rename…").assertDoesNotExist()
        compose.onNodeWithText("Show timestamps").performClick()
        val age =
            incoming
                .assertIsDisplayed()
                .fetchSemanticsNode()
                .config[SemanticsProperties.Text]
                .single()
                .text
        val outgoing =
            compose.onNode(
                hasAnyAncestor(hasTestTag("message-out")) and hasText(age),
                useUnmergedTree = true,
            )
        outgoing.assertIsDisplayed()
        compose.onNodeWithTag("thread-menu").performClick()
        compose.onNodeWithText("Hide timestamps").performClick()
        incoming.assertDoesNotExist()
        outgoing.assertDoesNotExist()
    }
}
