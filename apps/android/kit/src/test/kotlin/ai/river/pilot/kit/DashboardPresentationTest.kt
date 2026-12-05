package ai.river.pilot.kit

import java.time.LocalDate
import java.time.ZoneId
import java.util.Locale
import kotlin.test.Test
import kotlin.test.assertEquals

class DashboardPresentationTest {
    private val pr = DashboardPR(
        id = "pr", url = "https://github.com/acme/app/pull/42", number = 42, threadId = "console",
        threadTitle = "Console work", title = "Améliorer la recherche", state = "OPEN", autoMerge = false,
    )

    @Test
    fun groupsUseTheHostCheckReviewAndQueueStates() {
        assertEquals(PullRequestStage.Ready, pr.copy(checks = "passing", reviewDecision = "APPROVED").stage)
        assertEquals(PullRequestStage.Blocked, pr.copy(checks = "cancelled", isDraft = true).stage)
        assertEquals(PullRequestStage.Blocked, pr.copy(checks = "failing").stage)
        assertEquals(PullRequestStage.Blocked, pr.copy(mergeQueue = "ejected").stage)
        assertEquals(PullRequestStage.InFlight, pr.copy(mergeQueue = "queued", checks = "failed").stage)
        assertEquals(PullRequestStage.InFlight, pr.copy(autoMerge = true, reviewDecision = "CHANGES_REQUESTED").stage)
        assertEquals(PullRequestStage.InFlight, pr.copy(reviewDecision = "REVIEW_REQUIRED", checks = "passed").stage)
    }

    @Test
    fun searchIncludesBacklogAndMatchesWidthAccentsNumbersAndWorkResults() {
        val host = HostState(
            id = "mac", name = "Mac", online = false, lastSeen = 0,
            snapshot = Snapshot(
                listOf(thread("console", "Ｒésumé", placement = Placement.Backlog)),
                emptyList(), emptyList(), emptyMap(),
            ),
        )
        val history = history("mac", "result", "2026-11-02T07:00:00Z", "Résumé de la recherche")
        val hosted = HostedPR(host.id, pr)
        val index = DashboardSearch(ThreadTriage.fleet(listOf(host), includeBacklog = true), listOf(hosted), listOf(history), Locale.FRENCH)
        val resume = index.matches(" resumé ")
        assertEquals(listOf(ThreadKey("mac", "console")), resume.threads.map { it.key })
        assertEquals(listOf(history), resume.results)
        assertEquals(listOf(hosted), index.matches("ameliorer").pullRequests)
        assertEquals(listOf(hosted), index.matches("#４２").pullRequests)
        assertEquals(0, index.matches(" ").count)
    }

    @Test
    fun resultsAreDeduplicatedByOwnerAndGroupedOnLocalMidnight() {
        val first = history("a", "1", "2026-11-02T07:59:00Z", "Earlier")
        val second = history("b", "2", "2026-11-02T08:00:00Z", "Later")
        val copy = HostedHistory("b", first.entry)
        val malformed = history("c", "3", "", "Undated result")
        val merged = HostedHistory.merged(listOf(copy, first, malformed, second))
        assertEquals(listOf(second, first, malformed), merged)
        val days = HostedHistory.byDay(merged, ZoneId.of("America/Los_Angeles"))
        assertEquals(listOf(LocalDate.of(2026, 11, 2), LocalDate.of(2026, 11, 1), null), days.keys.toList())
        assertEquals(ThreadKey("owner", "console"), copy.key)
    }

    private fun history(host: String, id: String, at: String, text: String) =
        HostedHistory(host, HistoryEntry(id, "console", "owner", "Console work", at, "result", text))
}
