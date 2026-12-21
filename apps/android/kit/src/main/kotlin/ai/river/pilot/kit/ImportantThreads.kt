package ai.river.pilot.kit

import kotlinx.serialization.encodeToString

/**
 * Phone-local important thread marks, keyed by owner host and thread ID.
 *
 * Stored as a JSON array of [ThreadKey]s so older builds ignore the preference key and malformed
 * data degrades to an empty set instead of failing startup.
 */
object ImportantThreads {
    fun decode(raw: String?): Set<ThreadKey> {
        if (raw.isNullOrBlank()) return emptySet()
        return runCatching { RiverPilotJson.decodeFromString<List<ThreadKey>>(raw).toSet() }
            .getOrDefault(emptySet())
    }

    fun encode(keys: Set<ThreadKey>): String =
        RiverPilotJson.encodeToString(
            keys.sortedWith(compareBy<ThreadKey>({ it.host }, { it.thread }))
        )

    fun toggle(keys: Set<ThreadKey>, key: ThreadKey): Set<ThreadKey> =
        if (key in keys) keys - key else keys + key

    fun forgetHost(keys: Set<ThreadKey>, hostId: String): Set<ThreadKey> =
        keys.filterTo(linkedSetOf()) { it.host != hostId }

    /**
     * Collects the visible important rows from [sections] in sidebar order, deduplicated by
     * [ThreadKey]. Only active threads surface in the top Important section.
     */
    fun rows(
        sections: List<WarpSection>,
        important: Set<ThreadKey>,
        placement: Placement,
    ): List<ThreadRow> {
        if (placement != Placement.Active || important.isEmpty()) return emptyList()
        val seen = HashSet<ThreadKey>()
        return buildList {
            for (section in sections) {
                for (row in section.rows) {
                    if (
                        row.thread.placement == Placement.Active &&
                            row.key in important &&
                            seen.add(row.key)
                    ) {
                        add(row)
                    }
                }
            }
        }
    }
}
