package ai.river.pilot.kit

import java.time.Instant
import java.time.ZoneId
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString

/** Quick snooze durations for deferring a pending question on this phone. */
enum class SnoozePreset {
    OneHour,
    ThreeHours,
    TomorrowMorning;

    fun untilMillis(nowMillis: Long, zone: ZoneId = ZoneId.systemDefault()): Long =
        when (this) {
            OneHour -> nowMillis + ONE_HOUR_MILLIS
            ThreeHours -> nowMillis + THREE_HOURS_MILLIS
            TomorrowMorning ->
                Instant.ofEpochMilli(nowMillis)
                    .atZone(zone)
                    .toLocalDate()
                    .plusDays(1)
                    .atTime(9, 0)
                    .atZone(zone)
                    .toInstant()
                    .toEpochMilli()
        }

    companion object {
        private const val ONE_HOUR_MILLIS = 60L * 60L * 1_000L
        private const val THREE_HOURS_MILLIS = 3L * ONE_HOUR_MILLIS
    }
}

/**
 * Pending requests snoozed on this phone until a future UTC timestamp. Local to this device:
 * snoozing keeps the request open on the host without dismissing or answering it, and automatically
 * re-surfaces it once its deadline passes.
 */
@Serializable
data class SnoozedRequests(val until: Map<String, Long> = emptyMap()) {
    fun isSnoozed(hostId: String, threadId: String, itemId: String, nowMillis: Long): Boolean =
        untilMillis(hostId, threadId, itemId, nowMillis) != null

    fun untilMillis(hostId: String, threadId: String, itemId: String, nowMillis: Long): Long? =
        until[key(hostId, threadId, itemId)]?.takeIf { it > nowMillis }

    fun snooze(
        hostId: String,
        threadId: String,
        itemId: String,
        untilEpochMillis: Long,
    ): SnoozedRequests =
        SnoozedRequests(until + (key(hostId, threadId, itemId) to untilEpochMillis))

    fun unsnooze(hostId: String, threadId: String, itemId: String): SnoozedRequests {
        val target = key(hostId, threadId, itemId)
        return if (target in until) SnoozedRequests(until - target) else this
    }

    fun unsnoozeThread(hostId: String, threadId: String): SnoozedRequests {
        val prefix = "$hostId|$threadId|"
        val kept = until.filterKeys { !it.startsWith(prefix) }
        return if (kept.size == until.size) this else SnoozedRequests(kept)
    }

    fun forgetHost(hostId: String): SnoozedRequests {
        val prefix = "$hostId|"
        val kept = until.filterKeys { !it.startsWith(prefix) }
        return if (kept.size == until.size) this else SnoozedRequests(kept)
    }

    fun pruneExpired(nowMillis: Long): SnoozedRequests {
        val kept = until.filterValues { it > nowMillis }
        return if (kept.size == until.size) this else SnoozedRequests(kept)
    }

    /**
     * Drops expired snoozes and any snooze whose owning host has an authoritative live snapshot
     * that no longer lists the item as a pending request. Offline, cached, syncing, or unloaded
     * hosts retain their snoozes.
     */
    fun pruneResolved(hosts: List<HostState>, nowMillis: Long): SnoozedRequests {
        val pendingByHost =
            hosts
                .mapNotNull { host ->
                    if (!host.hasCurrentSnapshot) return@mapNotNull null
                    val snapshot = host.snapshot ?: return@mapNotNull null
                    val ids =
                        snapshot.items
                            .asSequence()
                            .filter { it.isPendingRequest }
                            .mapTo(HashSet()) { "${it.threadId}|${it.id}" }
                    host.id to ids
                }
                .toMap()
        val kept =
            until.filter { (entryKey, deadline) ->
                if (deadline <= nowMillis) return@filter false
                val sep = entryKey.indexOf('|')
                if (sep <= 0) return@filter false
                val hostId = entryKey.substring(0, sep)
                val pending = pendingByHost[hostId] ?: return@filter true
                entryKey.substring(sep + 1) in pending
            }
        return if (kept.size == until.size) this else SnoozedRequests(kept)
    }

    fun nextExpiryMillis(nowMillis: Long): Long? =
        until.values.filter { it > nowMillis }.minOrNull()

    companion object {
        fun key(hostId: String, threadId: String, itemId: String): String =
            "$hostId|$threadId|$itemId"
    }
}

/**
 * Persisted, observable phone-local snooze state for pending questions. Follows the same JSON
 * persistence pattern as [DocsStore]'s brief marks.
 */
class RequestSnoozes(
    saved: String? = null,
    private val save: (String) -> Unit = {},
    private val nowMillis: () -> Long = System::currentTimeMillis,
) {
    private val _state =
        MutableStateFlow(
            (saved?.let {
                    runCatching { RiverPilotJson.decodeFromString<SnoozedRequests>(it) }.getOrNull()
                } ?: SnoozedRequests())
                .pruneExpired(nowMillis())
        )
    val state: StateFlow<SnoozedRequests> = _state
    private val rechecks = MutableStateFlow(0L)

    private fun update(next: SnoozedRequests) {
        if (_state.value == next) return
        _state.value = next
        save(RiverPilotJson.encodeToString(next))
    }

    fun snooze(hostId: String, threadId: String, itemId: String, untilEpochMillis: Long) {
        update(
            _state.value
                .pruneExpired(nowMillis())
                .snooze(hostId, threadId, itemId, untilEpochMillis)
        )
    }

    fun snooze(
        hostId: String,
        threadId: String,
        itemId: String,
        preset: SnoozePreset,
        zone: ZoneId = ZoneId.systemDefault(),
    ) {
        val now = nowMillis()
        snooze(hostId, threadId, itemId, preset.untilMillis(now, zone))
    }

    fun unsnooze(hostId: String, threadId: String, itemId: String) {
        update(_state.value.unsnooze(hostId, threadId, itemId))
    }

    fun unsnoozeThread(hostId: String, threadId: String) {
        update(_state.value.unsnoozeThread(hostId, threadId))
    }

    fun forget(hostId: String) {
        update(_state.value.forgetHost(hostId))
    }

    fun pruneExpired(now: Long = nowMillis()) {
        update(_state.value.pruneExpired(now))
    }

    fun pruneResolved(hosts: List<HostState>, now: Long = nowMillis()) {
        update(_state.value.pruneResolved(hosts, now))
    }

    fun isSnoozed(
        hostId: String,
        threadId: String,
        itemId: String,
        now: Long = nowMillis(),
    ): Boolean = _state.value.isSnoozed(hostId, threadId, itemId, now)

    fun untilMillis(
        hostId: String,
        threadId: String,
        itemId: String,
        now: Long = nowMillis(),
    ): Long? = _state.value.untilMillis(hostId, threadId, itemId, now)

    fun nextExpiryMillis(now: Long = nowMillis()): Long? = _state.value.nextExpiryMillis(now)

    /**
     * Immediately prunes elapsed snoozes and restarts the expiry timer against the current wall
     * clock. Call when returning to the foreground so deep-sleep pauses in Handler timers cannot
     * leave expired or partially elapsed snoozes stale.
     */
    fun recheck(now: Long = nowMillis()) {
        pruneExpired(now)
        rechecks.value++
    }

    /**
     * Waits for the earliest active snooze deadline and prunes expired entries in a loop so early
     * wakeups (for example, if the wall clock steps backward during the delay) or foreground
     * [recheck] calls always reschedule against the current wall clock until the deadline passes.
     */
    suspend fun awaitAndPruneExpired(sleep: suspend (Long) -> Unit = { delay(it) }) {
        combine(state, rechecks) { _, _ -> }
            .collectLatest {
                while (true) {
                    val now = nowMillis()
                    pruneExpired(now)
                    val next = nextExpiryMillis(now) ?: break
                    sleep((next - now).coerceAtLeast(1L))
                }
            }
    }
}
