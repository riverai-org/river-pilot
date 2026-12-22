package ai.river.pilot.lab.fixtures

import ai.river.pilot.kit.Action
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.HostState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RiverPilotThread
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.ThreadTriage
import ai.river.pilot.ui.MoveSummary
import ai.river.pilot.ui.ThreadComputers
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** Local edits replace the same snapshot rows the sidebar reads, including the retired index. */
internal class ThreadSamples(id: String, private val longText: Boolean) {
    val limited = id == "sidebar-limited" || id == "warp-limited"
    private val studio =
        threadHost(
            longText,
            limited,
            online = id !in setOf("offline", "offline-threads", "disconnect-grace"),
        )
    var hosts by
        mutableStateOf(
            when (id) {
                "threads-empty",
                "retired-none" ->
                    listOf(
                        studio.copy(
                            warps = emptyList(),
                            snapshot =
                                studio.snapshot?.copy(
                                    threads = emptyList(),
                                    items = emptyList(),
                                    warps = emptyList(),
                                ),
                        )
                    )
                "threads-offline" -> listOf(studio.copy(snapshot = null, online = false))
                "threads-loading" -> listOf(studio.copy(snapshot = null, syncing = true))
                "threads-error" -> listOf(studio.copy(snapshot = null, error = "Unavailable"))
                "host-picker",
                "multi-host",
                "stop-all-scope" -> listOf(studio, secondaryComputer())
                else -> listOf(studio)
            }
        )
        private set

    var selected by mutableStateOf(ThreadGrouping.ALL_HOSTS)
    var placement by
        mutableStateOf(
            when (id) {
                "backlog" -> Placement.Backlog
                "retired",
                "retired-match",
                "retired-none",
                "retired-empty" -> Placement.Retired
                else -> Placement.Active
            }
        )
    var collapsed by
        mutableStateOf(
            if (id == "warp" || id == "warp-menu" || id == "arrange") {
                ThreadTriage.sections(hosts, null, placement)
                    .filter { it.warpId == "training" }
                    .map { it.id }
                    .toSet()
            } else emptySet()
        )
    var moves by mutableStateOf<List<MoveSummary>>(emptyList())
        private set

    var movesVisible by mutableStateOf(true)
    var expanded by mutableStateOf(id == "placement-review")
    private val previous = mutableMapOf<String, Placement>()
    private var sequence = 0

    init {
        if (id == "move-backlog" || id == "placement-review")
            move(ThreadKey(studio.id, "spike"), Placement.Backlog)
        if (id == "retire") move(ThreadKey(studio.id, "spike"), Placement.Retired)
        if (id == "placement-review") move(ThreadKey(studio.id, "notes"), Placement.Retired)
    }

    val computers: ThreadComputers
        get() =
            ThreadComputers(
                hosts,
                hosts,
                selected,
                hosts.associate { it.id to it.name },
                if (hosts.any { it.online }) ConnectionState.Open
                else ConnectionState.Offline("Disconnected"),
                emptyMap(),
                emptyMap(),
            )

    fun refresh() {
        hosts =
            hosts.map { host ->
                when {
                    host.snapshot == null -> threadHost(longText, limited)
                    !host.online -> host.copy(online = true)
                    else -> host
                }
            }
    }

    private fun edit(hostId: String, change: (RiverPilotThread) -> RiverPilotThread) {
        hosts =
            hosts.map { host ->
                if (host.id != hostId) return@map host
                val snapshot = host.snapshot ?: return@map host
                host.copy(snapshot = snapshot.copy(threads = snapshot.threads.map(change)))
            }
    }

    fun act(hostId: String, action: Action) {
        edit(hostId) { row ->
            when {
                action is Action.SetUnread && row.id == action.threadId ->
                    row.copy(unread = action.unread)
                action is Action.SetTitle && row.id == action.threadId ->
                    row.copy(title = action.title)
                action is Action.Stop && row.id == action.threadId ->
                    row.copy(status = ThreadStatus.Killed)
                else -> row
            }
        }
    }

    fun runScope(stop: Boolean, targets: List<HostState>) {
        for (host in targets) edit(host.id) { row ->
            when {
                stop && row.isRunning -> row.copy(status = ThreadStatus.Killed)
                !stop && row.status == ThreadStatus.Killed ->
                    row.copy(status = ThreadStatus.Running)
                else -> row
            }
        }
    }

    fun move(key: ThreadKey, target: Placement) {
        val row = hosts.first { it.id == key.host }.thread(key.thread) ?: return
        if (target == Placement.Active) {
            moves = moves.filterNot { it.key == key }
        } else {
            val move = MoveSummary(key, row.title, target, "move-${++sequence}")
            previous[move.token] = row.placement
            moves = listOf(move) + moves
            movesVisible = true
        }
        place(key, target)
    }

    private fun place(key: ThreadKey, target: Placement) {
        edit(key.host) { if (it.id == key.thread) it.copy(placement = target) else it }
        if (moves.isEmpty()) expanded = false
    }

    fun undo(token: String) {
        val move = moves.firstOrNull { it.token == token } ?: return
        moves = moves - move
        place(move.key, checkNotNull(previous.remove(token)))
    }

    fun arrange(hostId: String, action: Action): Boolean {
        val host = hosts.first { it.id == hostId }
        val snapshot = checkNotNull(host.snapshot)
        val next =
            when (action) {
                is Action.UpdateWarp -> {
                    val warps =
                        host.warps.map {
                            if (it.id == action.warp) it.copy(name = action.name) else it
                        }
                    host.copy(warps = warps, snapshot = snapshot.copy(warps = warps))
                }
                is Action.MoveWarp -> {
                    val (moving, others) =
                        snapshot.threads.partition {
                            it.warp == action.warp && it.placement == action.placement
                        }
                    val at =
                        others.indexOfFirst { it.id == action.before }.takeIf { it >= 0 }
                            ?: others.size
                    val ordered = others.toMutableList().apply { addAll(at, moving) }
                    host.copy(
                        snapshot =
                            snapshot.copy(
                                threads = ordered.mapIndexed { i, row -> row.copy(position = i) }
                            )
                    )
                }
                else -> return false
            }
        hosts = hosts.map { if (it.id == hostId) next else it }
        return true
    }
}
