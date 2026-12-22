package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.CheckLog
import ai.river.pilot.kit.DashboardPR
import ai.river.pilot.kit.MergeMethod
import ai.river.pilot.kit.MobileDashboard
import ai.river.pilot.kit.Need
import ai.river.pilot.kit.NeedPR
import ai.river.pilot.kit.NeedsList
import ai.river.pilot.kit.PullRequestCheck
import ai.river.pilot.kit.RiverPilotJson
import android.app.Application
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.imePadding
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.*
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import androidx.core.graphics.Insets
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import java.time.Instant
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.CompletableDeferred
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.encodeToJsonElement
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowDialog

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class PrReviewTest : RiverPilotJourneyBase() {
    private val url = "https://github.com/example/project/pull/42"
    private val merges = CopyOnWriteArrayList<JsonObject>()
    @Volatile private lateinit var row: DashboardPR
    @Volatile private var other: DashboardPR? = null
    private val app
        get() = RuntimeEnvironment.getApplication()

    private fun dashboard(
        checks: List<PullRequestCheck> = emptyList(),
        linked: Boolean = false,
        release: CompletableDeferred<Unit>? = null,
    ) {
        connect()
        val reporter = if (linked) host.secondHost else host.id
        row =
            DashboardPR(
                id = "review",
                url = url,
                number = 42,
                threadId = host.waitingThread,
                threadHost = host.id,
                threadTitle = host.waitingTitle,
                title = "Update project",
                state = "open",
                autoMerge = false,
                reviewDecision = "APPROVED",
                checks = if (checks.isEmpty()) "passed" else "pending",
                checkDetails = checks,
                lastCheckedAt = Instant.now().minusSeconds(if (linked) 570 else 0).toString(),
            )
        val need =
            Need(
                id = "review",
                kind = "pr_approval",
                title = "Review",
                url = url,
                threadId = host.waitingThread,
                pr = NeedPR(url = url, number = 42, readyToMerge = true),
            )
        host.needs = listOf(need)
        host.snapshotOverride = { _, snapshot ->
            val caps =
                snapshot.getValue("capabilities").jsonObject + ("mergePr" to JsonPrimitive(true))
            JsonObject(snapshot + ("capabilities" to JsonObject(caps)))
        }
        host.replyToCall = { computer, call, args ->
            when (call) {
                "needs" ->
                    if (computer == host.id) null
                    else RiverPilotJson.encodeToJsonElement(NeedsList(emptyList(), 0))
                "dashboard" -> {
                    val prs = if (computer == reporter) listOfNotNull(row, other) else emptyList()
                    RiverPilotJson.encodeToJsonElement(
                        MobileDashboard(
                            prs,
                            emptyList(),
                            totalPRs = prs.size,
                            moreHistory = false,
                            truncated = false,
                        )
                    )
                }
                "pr_check_log" -> JsonPrimitive("lint failure")
                "merge_pr" -> {
                    merges.add(args)
                    release?.await()
                    JsonObject(emptyMap())
                }
                else -> null
            }
        }
        if (linked) host.publishMacs(includeSecond = true)
        compose.runOnIdle { model.store.resync(host.id) }
        settled {
            model.store.needs.value[host.id]?.needs == listOf(need) &&
                model.dashboard.pullRequests(model.store).singleOrNull()?.let {
                    it.pr == row && model.dashboard.target(it, model.store) != null
                } == true
        }
    }

    @Test
    fun wholeCheckOpensGitHubAndFailedStepsStayInPilot() {
        val failed = "$url/checks/12"
        val pending = "$url/checks/13"
        dashboard(
            listOf(
                PullRequestCheck("Tests", "pending", pending, required = true),
                PullRequestCheck("Build", "passed", "https://example.org/build"),
                PullRequestCheck("Lint", "failed", failed),
                PullRequestCheck("Docs", "skipped"),
            )
        )
        openDetail()
        val tests = compose.onNode(hasText("Tests") and hasText("Pending · Required"))
        tests.assertHasClickAction().assertHeightIsAtLeast(48.dp).performClick()
        assertEquals(pending, shadowOf(app).nextStartedActivity.dataString)
        compose.onNodeWithText("Build").assertHasNoClickAction()
        compose.onNodeWithText("Docs").assertHasNoClickAction()
        compose.onNodeWithText("Lint").assertHasClickAction().performClick()
        assertEquals(failed, shadowOf(app).nextStartedActivity.dataString)
        compose.onNodeWithTag("pr-check-0").performClick()
        waitFor("pr-log-search")
        assertEquals(null, shadowOf(app).nextStartedActivity)
    }

    @Test
    fun failureAndPendingChecksPrecedeMergeWithNamesAndRequiredStatus() {
        dashboard(
            listOf(
                PullRequestCheck("Build", "passed", required = true),
                PullRequestCheck("Docs", "skipped"),
                PullRequestCheck("Unit", "pending", required = true),
                PullRequestCheck("Links", "failed", required = false),
            )
        )
        openDetail()
        fun top(name: String, status: String) =
            compose
                .onNode(hasText(name) and hasText(status))
                .assertIsDisplayed()
                .getBoundsInRoot()
                .top
        val failed = top("Links", "Failed")
        val action =
            compose.onNodeWithText("View failed steps").assertIsEnabled().getBoundsInRoot().top
        val pending = top("Unit", "Pending · Required")
        val passed = top("Build", "Passed · Required")
        val skipped = top("Docs", "Skipped")
        val summary =
            compose
                .onNodeWithTag("pr-check-summary")
                .assertTextEquals("1 failed · 1 pending · 1 passed · 1 skipped")
                .getBoundsInRoot()
                .top
        val merge = compose.onNodeWithTag("pr-merge").assertIsEnabled().getBoundsInRoot().top
        assertTrue(
            listOf(failed, action, pending, passed, skipped, summary, merge).zipWithNext().all {
                (a, b) ->
                a < b
            }
        )
        assertTrue(merges.isEmpty())
    }

    private fun openDetail() {
        compose.onNodeWithTag("tab-PullRequests").performClick()
        compose.onNodeWithTag("pr-review").performClick()
    }

    private fun refreshChecks() {
        row = row.copy(lastCheckedAt = Instant.parse(row.lastCheckedAt).plusSeconds(1).toString())
        host.changePullRequestTitle(row.title)
        settled { model.dashboard.pullRequests(model.store).any { it.pr == row } }
    }

    @Test
    fun oneThreadChipPagesOnlyThroughItsOwnOpenRequests() {
        dashboard()
        other =
            row.copy(
                id = "other",
                number = 41,
                url = "https://github.com/example/project/pull/41",
                checks = "pending",
            )
        refreshChecks()
        open(host.waitingThread)
        compose.onNodeWithText("2 PRs", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithTag("thread-pr").performClick()
        compose.onNodeWithText("1 of 2").assertIsDisplayed()
        assertEquals(url, model.selectedPR?.id)
        compose.onNodeWithTag("pr-next").performClick()
        assertEquals(other?.url, model.selectedPR?.id)
        compose.onNodeWithTag("pr-detail-done").performClick()
        other = other!!.copy(threadId = host.runningThread)
        refreshChecks()
        compose.onNodeWithText("#42", useUnmergedTree = true).assertIsDisplayed()
        compose.onNodeWithText("2 PRs", useUnmergedTree = true).assertDoesNotExist()
        compose.onNodeWithTag("thread-pr").performClick()
        compose.onNodeWithTag("pr-next").assertDoesNotExist()
    }

    @Test
    fun pagerUsesVisibleOrderKeepsItsBadgeStillAndRechecksTheSelectedPullRequest() {
        dashboard()
        // This URL sorts before #42, but the blocked group follows Ready in the list.
        val second =
            row.copy(
                id = "other",
                number = 41,
                url = "https://github.com/example/project/pull/41",
                title =
                    "Review a much longer change that needs several lines to describe in detail. "
                        .repeat(2),
                mergeable = "CONFLICTING",
            )
        other = second
        refreshChecks()
        openDetail()
        val badge = compose.onNodeWithText("1 of 2").fetchSemanticsNode().boundsInRoot
        val body = compose.onNodeWithTag("pr-detail")
        val original = body.fetchSemanticsNode().boundsInRoot
        val back = compose.onNodeWithTag("pr-detail-done").fetchSemanticsNode().boundsInRoot
        compose.onNodeWithTag("pr-previous").assertIsNotEnabled()
        compose.onNodeWithTag("pr-merge").performClick()
        compose.onNodeWithTag("pr-method-rebase").performClick()
        compose.onNodeWithTag("pr-merge-cancel").performClick()
        compose.mainClock.autoAdvance = false
        try {
            compose.onNodeWithTag("pr-next").performClick()
            compose.mainClock.advanceTimeBy(96)
            assertEquals(badge, compose.onNodeWithText("2 of 2").fetchSemanticsNode().boundsInRoot)
            assertEquals(
                back,
                compose.onNodeWithTag("pr-detail-done").fetchSemanticsNode().boundsInRoot,
            )
            assertTrue(body.fetchSemanticsNode().boundsInRoot.left > original.left)
            compose.mainClock.advanceTimeBy(300)
        } finally {
            compose.mainClock.autoAdvance = true
        }
        assertEquals(second.url, model.selectedPR?.id)
        compose.onNodeWithTag("pr-next").assertIsNotEnabled()
        compose.onNodeWithTag("pr-merge").assertIsNotEnabled()
        compose.onNodeWithTag("pr-merge-confirm").assertDoesNotExist()
        compose.onNodeWithText("example/project").assertIsDisplayed()
        compose.onNodeWithText("#41").assertIsDisplayed()
        other = second.copy(mergeable = "MERGEABLE")
        refreshChecks()
        compose.onNodeWithText("2 of 2").assertIsDisplayed()
        compose.onNodeWithTag("pr-merge").assertIsEnabled().performClick()
        compose.onNodeWithTag("pr-method-squash").assertIsSelected()
        compose.onNodeWithText(second.url).assertIsDisplayed()
        other = null
        refreshChecks()
        compose.onNodeWithTag("pr-merge-confirm").assertDoesNotExist()
        compose.onNodeWithTag("pr-merge").assertIsNotEnabled()
        compose.onNodeWithTag("pr-previous").performClick()
        compose.onNodeWithText("example/project").assertIsDisplayed()
        compose.onNodeWithText("#42").assertIsDisplayed()
        compose.onNodeWithTag("pr-detail-done").performClick()
        compose.onNodeWithTag("pr-review").assertIsDisplayed()
        assertTrue(merges.isEmpty())
    }

    @Test
    @Config(qualifiers = "w320dp-h640dp")
    fun longRepositoryKeepsTheNumberVisibleBesideThePageBadgeAtDoubleSize() {
        dashboard()
        val repo = "example/" + "long-name-".repeat(8)
        other = row.copy(id = "other", url = "https://github.com/$repo/pull/1234", number = 1234)
        refreshChecks()
        compose.runOnIdle { fontScale.floatValue = 2f }
        compose.onNodeWithTag("tab-PullRequests").performClick()
        compose.onNodeWithTag("pr-other").performScrollTo().performClick()
        val number = compose.onNodeWithText("#1234").assertIsDisplayed()
        val layout = number.layout()
        assertEquals(1, layout.lineCount)
        assertEquals(5, layout.getLineEnd(0))
        assertTrue(
            "${layout.size} vs ${layout.getLineRight(0)}, ${layout.getLineBottom(0)}",
            layout.getLineRight(0) <= layout.size.width &&
                layout.getLineBottom(0) <= layout.size.height,
        )
        val badge = compose.onNodeWithText("1 of 2").assertIsDisplayed().getBoundsInRoot()
        assertTrue(number.getBoundsInRoot().right <= badge.left)
        assertTrue(compose.onNodeWithText(repo).layout().hasVisualOverflow)
    }

    @Test
    fun conflictsAndUnavailableStatusRevokeConfirmationEvenWithPassingChecks() {
        dashboard()
        openDetail()
        val merge = compose.onNodeWithTag("pr-merge")
        merge.performClick()
        row = row.copy(mergeable = "CONFLICTING")
        refreshChecks()
        compose.onNodeWithTag("pr-merge-confirm").assertDoesNotExist()
        compose.onNodeWithText("Conflicts").assertIsDisplayed()
        merge.assertIsNotEnabled()
        row =
            row.copy(
                mergeable = null,
                checkUnavailable = true,
                checkDetails = listOf(PullRequestCheck("Lint", "passed")),
            )
        refreshChecks()
        compose.onNodeWithText("Status unavailable").assertIsDisplayed()
        compose.onNodeWithTag("pr-check-0").assertDoesNotExist()
        compose.onNodeWithTag("pr-check-summary").assertDoesNotExist()
        merge.assertIsNotEnabled()
        row = row.copy(checkUnavailable = false)
        refreshChecks()
        merge.assertIsEnabled()
        assertTrue(merges.isEmpty())
    }

    @Test
    fun refreshPreservesLogAndSearchButNeverReusesConfirmation() {
        dashboard(listOf(PullRequestCheck("Lint", "failed", required = false)))
        openDetail()
        compose.onNodeWithTag("pr-check-0").performClick()
        waitFor("pr-log-search")
        compose.onNodeWithText("Lint").assertIsDisplayed()
        compose.onNodeWithTag("pr-log-search").performTextInput("failure")
        refreshChecks()
        compose.onNodeWithTag("pr-log-search").assertTextContains("failure")
        compose.onNodeWithTag("pr-detail-done").performClick()
        compose.onNodeWithTag("pr-merge").performClick()
        compose.onNodeWithTag("pr-method-rebase").performClick()
        refreshChecks()
        compose.onNodeWithTag("pr-merge-confirm").assertDoesNotExist()
        compose.onNodeWithTag("pr-merge").assertIsEnabled()
        assertTrue(merges.isEmpty())
    }

    @Test
    fun backFromLogThenFromMethodsAndCancelReturnToTheSameDetail() {
        dashboard(listOf(PullRequestCheck("Lint", "failed", required = false)))
        openDetail()
        compose.onNodeWithTag("pr-check-0").performClick()
        compose.onNodeWithTag("pr-detail-done").assertContentDescriptionEquals("Back")
        backOnTheSheet()
        compose.onNodeWithTag("pr-check-0").assertIsDisplayed()
        val merge = compose.onNodeWithTag("pr-merge")
        merge.performClick()
        compose.onNodeWithTag("pr-method-rebase").performClick()
        backOnTheSheet()
        compose.onNodeWithTag("pr-merge-confirm").assertDoesNotExist()
        merge.assertIsDisplayed().performClick()
        compose.onNodeWithTag("pr-method-squash").assertIsSelected()
        compose.onNodeWithTag("pr-merge-cancel").performClick()
        compose
            .onNodeWithTag("pr-detail-done")
            .assertContentDescriptionEquals("Back")
            .performClick()
        compose.onNodeWithTag("pr-detail").assertDoesNotExist()
        compose.onNodeWithTag("pr-review").assertIsDisplayed()
        assertTrue(merges.isEmpty())
    }

    @Test
    fun onlyNamedActionSubmitsOnceAndAnUnconfirmedReplyDoesNotRetry() {
        val release = CompletableDeferred<Unit>()
        dashboard(release = release)
        openDetail()
        val merge = compose.onNodeWithTag("pr-merge")
        merge.performClick()
        compose.onNodeWithTag("pr-method-rebase").performClick().assertIsSelected()
        assertTrue(merges.isEmpty())
        val confirm = compose.onNodeWithTag("pr-merge-confirm")
        try {
            confirm
                .assertIsDisplayed()
                .assertTextEquals(MergeMethod.Rebase.title)
                .performSemanticsAction(SemanticsActions.OnClick) { click ->
                    click()
                    click()
                }
            settled { merges.isNotEmpty() }
            confirm.assertDoesNotExist()
            merge.assertIsNotEnabled()
        } finally {
            release.complete(Unit)
        }
        settled { model.dashboard.merges.value[url]?.pending == false }
        compose.onNodeWithText(app.getString(R.string.pr_merge_unconfirmed)).assertIsDisplayed()
        compose.onNodeWithTag("pr-merge-result").assertDoesNotExist()
        merge.assertIsEnabled().performClick()
        compose.onNodeWithTag("pr-merge-cancel").performClick()
        assertEquals(JsonPrimitive("rebase"), merges.single()["method"])
        assertEquals(JsonPrimitive(url), merges.single()["url"])
    }

    @Test
    @Config(qualifiers = "w320dp-h480dp")
    fun narrowSheetAtDoubleSizeKeepsTheWarningAndNamedActionReachable() {
        dashboard()
        openDetail()
        compose.onNodeWithTag("pr-merge").performScrollTo().performClick()
        compose.runOnIdle { fontScale.floatValue = 2f }
        val action = compose.onNodeWithTag("pr-merge-confirm")
        action.assertIsNotDisplayed()
        compose.onNodeWithTag("pr-method-merge").performScrollTo().performClick()
        compose
            .onNodeWithText(app.getString(R.string.pr_merge_warning))
            .performScrollTo()
            .assertIsDisplayed()
        action.performScrollTo().assertIsDisplayed()
        action.assertTextEquals(MergeMethod.Merge.title)
        val label =
            compose.onNode(
                hasText(MergeMethod.Merge.title) and hasAnyAncestor(hasTestTag("pr-merge-confirm")),
                useUnmergedTree = true,
            )
        assertFalse(label.layout().hasVisualOverflow)
        compose.onNodeWithTag("pr-merge-cancel").assertIsDisplayed().performClick()
        assertTrue(merges.isEmpty())
    }

    @Test
    fun offlineRevokesConfirmationAndLeavesReadOnlyDetail() {
        dashboard()
        openDetail()
        compose.onNodeWithTag("pr-merge").performClick()
        compose.onNodeWithTag("pr-merge-confirm").assertIsDisplayed()
        host.publishOffline()
        waitFor("pr-merge-confirm", present = false)
        val merge = compose.onNodeWithTag("pr-merge").assertIsNotEnabled().getBoundsInRoot()
        val caption =
            compose.onNodeWithTag("pr-merge-caption").assertIsDisplayed().getBoundsInRoot()
        assertTrue(caption.top >= merge.bottom + 7.dp)
        compose.onNodeWithTag("pr-copy-link").assertIsEnabled()
        assertTrue(merges.isEmpty())
    }

    @Test
    fun compactBadgesReflowWithoutTruncationAtLargeType() {
        dashboard()
        compose.onNodeWithTag("tab-PullRequests").performClick()
        val passed = compose.onNodeWithText("Checks passed", useUnmergedTree = true)
        val approved = compose.onNodeWithText("Approved", useUnmergedTree = true)
        assertEquals(passed.getBoundsInRoot().top, approved.getBoundsInRoot().top)
        compose.runOnIdle { fontScale.floatValue = 2f }
        assertTrue(approved.getBoundsInRoot().top >= passed.getBoundsInRoot().bottom)
        for (node in listOf(passed, approved)) {
            val layout = node.assertIsDisplayed().layout()
            // FlowRow can give the paragraph more width than the pill. Check the actual glyphs.
            assertEquals(1, layout.lineCount)
            assertEquals(layout.layoutInput.text.length, layout.getLineEnd(0))
            assertFalse(layout.isLineEllipsized(0))
            assertTrue(layout.getLineRight(0) <= layout.size.width)
            assertTrue(layout.getLineBottom(0) <= layout.size.height)
        }
    }

    @Test
    fun linkedChecksExpireWhileChoosingWithoutAnotherDashboardUpdate() {
        dashboard(linked = true)
        openInbox()
        compose.onNodeWithTag("needs-filter-pullRequests").performScrollTo().performClick()
        compose.onNodeWithTag("need-review").performClick()
        compose.onNodeWithTag("merge-need-review").assertIsEnabled()
        compose.onNodeWithTag("open-need-review").performClick()
        compose.onNodeWithTag("pr-next").assertDoesNotExist()
        compose.onNodeWithTag("pr-merge").performClick()
        compose.runOnIdle { fontScale.floatValue = 2f }
        compose.onNodeWithText(url).performScrollTo().assertIsDisplayed()
        val owner = checkNotNull(model.store.host(host.id)).name
        compose
            .onNodeWithText(app.getString(R.string.pr_merge_consequences, owner))
            .performScrollTo()
            .assertIsDisplayed()
        compose
            .onNodeWithText(app.getString(R.string.pr_merge_warning))
            .performScrollTo()
            .assertIsDisplayed()
        for ((method, description) in
            listOf(
                MergeMethod.Squash to R.string.pr_squash_history,
                MergeMethod.Rebase to R.string.pr_rebase_history,
                MergeMethod.Merge to R.string.pr_merge_history,
            )) {
            val choice = compose.onNodeWithTag("pr-method-${method.wire}")
            choice
                .assertTextContains(app.getString(description))
                .performScrollTo()
                .assertIsDisplayed()
                .performClick()
                .assertIsSelected()
            compose.onNodeWithTag("pr-merge-confirm").assertTextEquals(method.title)
        }
        compose.mainClock.advanceTimeBy(31_000)
        compose.onNodeWithTag("pr-merge-confirm").assertDoesNotExist()
        compose.onNodeWithTag("pr-merge").assertIsNotEnabled()
        compose.onNodeWithTag("pr-copy-link").assertIsEnabled()
        compose.onNodeWithTag("pr-detail-done").performClick()
        compose.onNodeWithTag("merge-need-review").assertDoesNotExist()
        compose.onNodeWithTag("open-need-review").assertIsEnabled()
        assertTrue(merges.isEmpty())
    }

    private fun SemanticsNodeInteraction.layout(): TextLayoutResult {
        val results = mutableListOf<TextLayoutResult>()
        performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(results) }
        return results.single()
    }

    @Test
    @Config(qualifiers = "w720dp-h400dp-land")
    fun shortLogSheetKeepsMatchAboveKeyboardAtDoubleType() {
        val log =
            CheckLog(List(50) { "output $it" } + "lint failure", truncated = true, copyText = null)
        compose.setContent {
            RiverPilotTheme(readingPercent = 200) {
                PilotSheet(onDismiss = {}) {
                    SheetHeader("Failed steps", {}, label = "Back")
                    Column(Modifier.imePadding()) { CheckLogContent(log, "Lint") }
                }
            }
        }
        val search = compose.onNodeWithTag("pr-log-search")
        search.performClick()
        compose.runOnUiThread {
            val view = checkNotNull(ShadowDialog.getLatestDialog().window).decorView
            val height = (view.resources.displayMetrics.density * 140).toInt()
            ViewCompat.dispatchApplyWindowInsets(
                view,
                WindowInsetsCompat.Builder()
                    .setInsets(WindowInsetsCompat.Type.ime(), Insets.of(0, 0, 0, height))
                    .build(),
            )
        }
        search.assertIsDisplayed().performTextInput("failure")
        settled { compose.onAllNodesWithText("lint failure").fetchSemanticsNodes().isNotEmpty() }
        val hit = compose.onNodeWithText("lint failure").assertIsDisplayed().assertIsSelected()
        assertTrue(hit.getBoundsInRoot().bottom <= 260.dp)
        compose.onNodeWithTag("pr-log-match").performScrollTo().assertIsDisplayed()
        search.performScrollTo().assertIsDisplayed()
    }

    @Test
    fun logSearchRevealsMatchesInsideWrappedLinesAtLargeTypeAndHidesIdleArrows() {
        val first = "x".repeat(1600) + "Failure"
        val second = "second failure"
        val lines = listOf(first) + List(60) { "output $it" } + second
        compose.setContent {
            RiverPilotTheme(readingPercent = 200) {
                Column { LogSearch(lines, checkName = "Lint") }
            }
        }
        val previous =
            compose.onNodeWithContentDescription(app.getString(R.string.pr_previous_match))
        val next = compose.onNodeWithContentDescription(app.getString(R.string.pr_next_match))
        previous.assertDoesNotExist()
        next.assertDoesNotExist()
        val search = compose.onNodeWithTag("pr-log-search")
        search.performTextInput("failure")
        settled { compose.onAllNodesWithText("1 of 2").fetchSemanticsNodes().isNotEmpty() }
        val item = compose.onNodeWithText(first).assertIsSelected()
        val layout = item.layout()
        assertTrue(layout.lineCount > 1 && !layout.hasVisualOverflow)
        val highlight = layout.layoutInput.text.spanStyles.single()
        assertEquals(first.indexOf("Failure"), highlight.start)
        assertEquals(first.length, highlight.end)
        val match = layout.getBoundingBox(highlight.start)
        val y = item.fetchSemanticsNode().positionInRoot.y + match.center.y
        val viewport = compose.onNodeWithTag("pr-check-log").fetchSemanticsNode().boundsInRoot
        assertTrue(
            "Wrapped hit at $y should be inside $viewport",
            y in viewport.top..viewport.bottom,
        )
        next.assertIsDisplayed().performClick()
        compose.onNodeWithText(second).assertIsDisplayed().assertIsSelected()
        previous.performClick()
        item.assertIsSelected()
        search.performTextReplacement("missing")
        previous.assertDoesNotExist()
        next.assertDoesNotExist()
    }
}
