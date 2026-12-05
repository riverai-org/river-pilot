package ai.river.pilot.kit

/**
 * Links GitHub pull request references in reply prose: the rules of the desktop's
 * `src/prLinks.ts`, over the Markdown `source` of one message.
 *
 * `owner/repo#N` links to that repository, and `name #N` to the one known repository called
 * `name`: the workspace's, or one the message links to or names as `owner/repo#N`. A bare `#N`
 * links to the workspace repository only when its paragraph names no other repository, because
 * then the number could belong to either; an unlinked number is better than a link to the wrong
 * pull request.
 */
class GitHubReferences(
    source: String,
    private val workspace: Repository?,
) {
    data class Repository(
        val url: String,
        /** `owner/repo`, lower case. */
        val path: String,
        /** `repo`, lower case. */
        val name: String,
    )

    /** The repositories the message could mean by each short name. */
    private val known: Map<String, List<Repository>>

    /** Every repository path a short name could mean, including plain `owner/repo` mentions. */
    private val named: Map<String, Set<String>>

    init {
        val found =
            listOfNotNull(workspace) +
                githubUrls.findAll(source).mapNotNull { repository(it.groupValues[1], it.groupValues[2]) } +
                references.findAll(source).mapNotNull { match ->
                    match.groupValues[1].takeIf { it.isNotEmpty() }?.let { repository(it, match.groupValues[2]) }
                }
        known = found.distinctBy { it.path }.groupBy { it.name }
        // A plain `owner/repo` may be a file path, so it never becomes a link target, but a
        // repository it could name makes that short name ambiguous.
        named =
            (known.values.flatten() + qualified.findAll(source).mapNotNull { repository(it.groupValues[1], it.groupValues[2]) })
                .groupBy({ it.name }, { it.path })
                .mapValues { it.value.toSet() }
    }

    /** Whether `paragraph`, a paragraph's or table cell's source, names a repository other than the workspace's. */
    fun ambiguous(paragraph: String): Boolean {
        val workspace = workspace ?: return true
        if (githubUrls.findAll(paragraph).any { repository(it.groupValues[1], it.groupValues[2])?.path != workspace.path }) return true
        for (pattern in listOf(references, qualified)) {
            if (pattern.findAll(paragraph).any { it.groupValues[1].isNotEmpty() && repository(it.groupValues[1], it.groupValues[2])?.path != workspace.path }) {
                return true
            }
        }
        return known.any { (name, repositories) ->
            repositories.any { it.path != workspace.path } &&
                Regex("(?<![\\p{L}\\p{N}_/.-])${Regex.escape(name)}(?![\\p{L}\\p{N}_/-])", RegexOption.IGNORE_CASE).containsMatchIn(paragraph)
        }
    }

    /** `text`, one run of literal prose, with its references linked except at the `escaped` hashes. */
    fun link(
        text: String,
        escaped: Set<Int>,
        ambiguous: Boolean,
    ): List<Inline> {
        val parts = mutableListOf<Inline>()
        var offset = 0
        for (match in references.findAll(text)) {
            val (owner, name, space, number) = match.destructured
            if (match.range.last - number.length in escaped) continue
            var start = match.range.first
            var target = if (owner.isNotEmpty()) repository(owner, name) else null
            if (owner.isEmpty() && name.isNotEmpty()) {
                val paths = named[name.lowercase()]
                if (paths?.size == 1) target = known[name.lowercase()]?.firstOrNull()
                // A repository name that is not a unique target leaves its number unlinked.
                if (target == null && (paths != null || space.isEmpty())) continue
                if (target == null) start = match.range.last + 1 - number.length - 1
            }
            if (target == null && owner.isEmpty() && !ambiguous) target = workspace
            if (target == null) continue
            if (start > offset) parts += Inline.Plain(text.substring(offset, start))
            parts += Inline.Linked("${target.url}/pull/$number", listOf(Inline.Plain(text.substring(start, match.range.last + 1))))
            offset = match.range.last + 1
        }
        if (offset == 0) return listOf(Inline.Plain(text))
        if (offset < text.length) parts += Inline.Plain(text.substring(offset))
        return parts
    }

    companion object {
        private const val OWNER = "[a-z\\d](?:[a-z\\d-]*[a-z\\d])?"
        private const val REPO = "[a-z\\d._-]+"

        // In prose a trailing period ends the sentence, as in GFM autolinks; elsewhere it is part of the name.
        private const val PROSE_REPO = "[a-z\\d._-]*[a-z\\d_-]"
        private val repositoryUrl = Regex("https://github\\.com/($OWNER)/($REPO)/?", RegexOption.IGNORE_CASE)
        private val githubUrls = Regex("https://github\\.com/($OWNER)/($PROSE_REPO)", RegexOption.IGNORE_CASE)
        private val qualified = Regex("(?<![\\p{L}\\p{N}_/.-])($OWNER)/($PROSE_REPO)(?![\\p{L}\\p{N}_/])", RegexOption.IGNORE_CASE)
        private val references =
            Regex(
                "(?<![\\p{L}\\p{N}_/#\\\\])(?:(?:($OWNER)/)?($PROSE_REPO)( ?))?#([1-9]\\d{0,14})(?![\\p{L}\\p{N}_/-])",
                RegexOption.IGNORE_CASE,
            )

        /** The repository a workspace's GitHub URL names, or null for anything else. */
        fun repository(url: String?): Repository? =
            url?.let(repositoryUrl::matchEntire)?.let { repository(it.groupValues[1], it.groupValues[2]) }

        private fun repository(
            owner: String,
            name: String,
        ): Repository? =
            if (name == "." || name == "..") {
                null
            } else {
                Repository("https://github.com/$owner/$name", "$owner/$name".lowercase(), name.lowercase())
            }
    }
}
