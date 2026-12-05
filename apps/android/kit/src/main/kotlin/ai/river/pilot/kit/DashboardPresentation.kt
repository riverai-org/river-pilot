package ai.river.pilot.kit

import java.text.Normalizer
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.util.Locale

enum class PullRequestStage(val title: String) {
    Ready("Ready to merge"),
    Blocked("Blocked"),
    InFlight("In flight"),
}

private val DashboardPR.checksResult: String?
    get() = when (checks) {
        "passing" -> "passed"
        "failing" -> "failed"
        else -> checks
    }

val DashboardPR.stage: PullRequestStage
    get() = when {
        mergeQueue == "queued" || autoMerge -> PullRequestStage.InFlight
        checksResult == "failed" || checksResult == "cancelled" ||
            reviewDecision == "CHANGES_REQUESTED" || mergeQueue == "ejected" -> PullRequestStage.Blocked
        isDraft == true || checksResult == "pending" || reviewDecision == "REVIEW_REQUIRED" -> PullRequestStage.InFlight
        else -> PullRequestStage.Ready
    }

enum class PullRequestBadge(val label: String, val tone: Tone = Tone.Plain) {
    Draft("Draft"), Passing("Checks passed", Tone.Good), Failing("Checks failed", Tone.Bad),
    Cancelled("Checks cancelled", Tone.Bad), Pending("Checks running", Tone.Running),
    Approved("Approved", Tone.Good), ChangesRequested("Changes requested", Tone.Bad), ReviewRequired("Review required"),
    Queued("In merge queue"), Ejected("Removed from merge queue", Tone.Bad), AutoMerge("Auto-merge on");

    enum class Tone { Good, Bad, Running, Plain }
}

val DashboardPR.badges: List<PullRequestBadge>
    get() = listOfNotNull(
        PullRequestBadge.Draft.takeIf { isDraft == true },
        when (checksResult) {
            "passed" -> PullRequestBadge.Passing
            "failed" -> PullRequestBadge.Failing
            "cancelled" -> PullRequestBadge.Cancelled
            "pending" -> PullRequestBadge.Pending
            else -> null
        },
        when (reviewDecision) {
            "APPROVED" -> PullRequestBadge.Approved
            "CHANGES_REQUESTED" -> PullRequestBadge.ChangesRequested
            "REVIEW_REQUIRED" -> PullRequestBadge.ReviewRequired
            else -> null
        },
        when (mergeQueue) {
            "queued" -> PullRequestBadge.Queued
            "ejected" -> PullRequestBadge.Ejected
            else -> null
        },
        PullRequestBadge.AutoMerge.takeIf { autoMerge },
    )

val DashboardPR.checksAndReview: List<String> get() = badges.map { it.label }

data class HostedHistory(val hostId: String, val entry: HistoryEntry) {
    val key = ThreadKey(entry.threadHost ?: hostId, entry.threadId)
    val id = "${key.host}/${entry.id}"
    val instant: Instant? = runCatching { Instant.parse(entry.at) }.getOrNull()

    companion object {
        fun merged(entries: List<HostedHistory>): List<HostedHistory> =
            entries.sortedBy { it.hostId }.distinctBy { it.id }
                .sortedWith(compareByDescending<HostedHistory> { it.instant }.thenBy { it.id })

        fun byDay(entries: List<HostedHistory>, zone: ZoneId): Map<LocalDate?, List<HostedHistory>> =
            entries.groupBy { it.instant?.atZone(zone)?.toLocalDate() }
    }
}

data class DashboardMatches(
    val threads: List<ThreadRow>,
    val pullRequests: List<HostedPR>,
    val results: List<HostedHistory>,
) {
    val count: Int get() = threads.size + pullRequests.size + results.size
}

/** Normalize the cached records once, then do bounded matching locally as the user types. */
class DashboardSearch(
    threads: List<ThreadRow>,
    prs: List<HostedPR>,
    history: List<HostedHistory>,
    private val locale: Locale = Locale.getDefault(),
) {
    private val marks = Regex("\\p{M}+")
    private fun normalized(text: String) =
        Normalizer.normalize(text.lowercase(locale), Normalizer.Form.NFKD).replace(marks, "")

    private val threadTitles = threads.map { it to listOf(normalized(it.thread.title)) }
    private val pullRequests = prs.map { it to listOfNotNull(normalized(it.pr.title), it.pr.number?.let { n -> "#$n" }) }
    private val results = history.map { it to listOf(normalized(it.entry.text), normalized(it.entry.threadTitle)) }

    fun matches(query: String): DashboardMatches {
        val needle = normalized(query.trim())
        fun <T> matching(records: List<Pair<T, List<String>>>): List<T> =
            if (needle.isEmpty()) emptyList()
            else records.asSequence().filter { (_, fields) -> fields.any { needle in it } }.take(25).map { it.first }.toList()
        return DashboardMatches(matching(threadTitles), matching(pullRequests), matching(results))
    }
}
